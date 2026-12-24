use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::NaiveDate;
use reqwest::Client;
use serde::Deserialize;

use crate::config::CrossRefConfig;
use crate::error::PaperError;
use crate::models::{Author, Paper, SearchQuery, SearchResult, SearchType, SortBy};
use crate::ports::provider::PaperProvider;
use crate::providers::response::check_response;

/// Largest `rows` CrossRef's works endpoint accepts.
const CROSSREF_PAGE_MAX: usize = 100;

// Search response: message contains items array
#[derive(Debug, Deserialize)]
struct CrSearchResponse {
    message: CrSearchMessage,
}

#[derive(Debug, Deserialize)]
struct CrSearchMessage {
    #[serde(rename = "total-results")]
    total_results: usize,
    items: Vec<CrWork>,
}

// DOI lookup response: message IS the work directly
#[derive(Debug, Deserialize)]
struct CrDoiResponse {
    message: CrWork,
}

#[derive(Debug, Deserialize, Default)]
struct CrWork {
    #[serde(rename = "DOI")]
    doi: Option<String>,
    title: Option<Vec<String>>,
    author: Option<Vec<CrAuthor>>,
    #[serde(rename = "abstract")]
    abstract_text: Option<String>,
    published: Option<CrDate>,
    #[serde(rename = "is-referenced-by-count")]
    cited_by_count: Option<u64>,
    link: Option<Vec<CrLink>>,
}

#[derive(Debug, Deserialize)]
struct CrAuthor {
    given: Option<String>,
    family: Option<String>,
    affiliation: Option<Vec<CrAffiliation>>,
}

#[derive(Debug, Deserialize)]
struct CrAffiliation {
    /// Absent where the publisher deposited only an identifier of the place.
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CrDate {
    #[serde(rename = "date-parts")]
    date_parts: Vec<Vec<Option<u32>>>,
}

#[derive(Debug, Deserialize)]
struct CrLink {
    #[serde(rename = "URL")]
    url: String,
    #[serde(rename = "content-type")]
    content_type: Option<String>,
}

pub struct CrossRefProvider {
    client: Client,
    base_url: String,
    mailto: Option<String>,
}

impl CrossRefProvider {
    pub fn new(config: &CrossRefConfig) -> Result<Self> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            .build()
            .context("Failed to build HTTP client")?;

        Ok(Self {
            client,
            base_url: config.base_url.clone(),
            mailto: config.mailto.clone(),
        })
    }

    fn parse_date(date: &CrDate) -> Option<NaiveDate> {
        let parts = date.date_parts.first()?;
        let year = (*parts.first()?)? as i32;
        let month = parts.get(1).and_then(|m| *m).unwrap_or(1);
        let day = parts.get(2).and_then(|d| *d).unwrap_or(1);
        NaiveDate::from_ymd_opt(year, month, day)
    }

    fn cr_work_to_paper(&self, work: CrWork) -> Paper {
        let title = work
            .title
            .and_then(|t| t.into_iter().next())
            .unwrap_or_default();

        let authors = work
            .author
            .unwrap_or_default()
            .into_iter()
            .map(|a| {
                let name = match (a.given, a.family) {
                    (Some(g), Some(f)) => format!("{} {}", g, f),
                    (None, Some(f)) => f,
                    (Some(g), None) => g,
                    (None, None) => String::new(),
                };
                let affiliations = a
                    .affiliation
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|aff| aff.name)
                    .collect();
                Author { name, affiliations }
            })
            .collect();

        let publication_date = work.published.as_ref().and_then(Self::parse_date);

        let mut download_urls = Vec::new();
        if let Some(links) = work.link {
            for link in links {
                if link.content_type.as_deref() == Some("application/pdf") {
                    download_urls.push(link.url);
                }
            }
        }

        Paper {
            id: work.doi.clone().unwrap_or_default(),
            title,
            authors,
            abstract_text: work.abstract_text,
            publication_date,
            doi: work.doi,
            download_urls,
            cited_by_count: work.cited_by_count,
            source: String::from("crossref"),
        }
    }

    fn build_search_url(&self, query: &SearchQuery) -> Result<String, PaperError> {
        let mut params: Vec<(&str, String)> = Vec::new();

        match query.search_type {
            SearchType::Title => params.push(("query.bibliographic", query.query.clone())),
            SearchType::Author => params.push(("query.author", query.query.clone())),
            _ => params.push(("query", query.query.clone())),
        }

        // Pagination
        let rows = query.max_results.min(CROSSREF_PAGE_MAX);
        params.push(("rows", rows.to_string()));
        params.push(("offset", query.offset.to_string()));

        // Sort
        match query.sort_by {
            SortBy::Date => {
                params.push(("sort", String::from("published")));
                params.push(("order", String::from("desc")));
            }
            SortBy::Citations => {
                params.push(("sort", String::from("is-referenced-by-count")));
                params.push(("order", String::from("desc")));
            }
            SortBy::Relevance => {}
        }

        // Date filter
        if let Some(ref df) = query.date_filter {
            let mut filters = Vec::new();
            if let Some(after) = df.after {
                filters.push(format!("from-pub-date:{}", after.format("%Y-%m-%d")));
            }
            if let Some(before) = df.before {
                let inclusive = before - chrono::Duration::days(1);
                filters.push(format!("until-pub-date:{}", inclusive.format("%Y-%m-%d")));
            }
            if !filters.is_empty() {
                params.push(("filter", filters.join(",")));
            }
        }

        // Polite pool
        if let Some(ref email) = self.mailto {
            params.push(("mailto", email.clone()));
        }

        let base = format!("{}/works", self.base_url);
        let url = url::Url::parse_with_params(&base, &params)
            .map_err(|e| PaperError::InvalidInput(e.to_string()))?;

        Ok(url.to_string())
    }
}

#[async_trait]
impl PaperProvider for CrossRefProvider {
    fn name(&self) -> &'static str {
        "crossref"
    }

    fn priority(&self) -> u8 {
        70
    }

    fn supported_search_types(&self) -> Vec<SearchType> {
        vec![
            SearchType::Keywords,
            SearchType::Title,
            SearchType::Author,
            SearchType::DOI,
        ]
    }

    async fn search_by_query(&self, query: &SearchQuery) -> Result<SearchResult, PaperError> {
        let url = self.build_search_url(query)?;
        let response = self.client.get(&url).send().await?;

        check_response(&response, "crossref")?;

        let body: CrSearchResponse =
            crate::providers::response::parse_json_or_log(response, "crossref").await?;

        let papers: Vec<Paper> = body
            .message
            .items
            .into_iter()
            .map(|w| self.cr_work_to_paper(w))
            .collect();

        let next_offset = query
            .offset
            .saturating_add(query.max_results.min(CROSSREF_PAGE_MAX));
        let next_offset = if next_offset < body.message.total_results {
            Some(next_offset)
        } else {
            None
        };

        Ok(SearchResult {
            papers,
            total_results: body.message.total_results,
            next_offset,
            provider: String::from("crossref"),
            provider_failures: Vec::new(),
        })
    }

    async fn get_by_doi(&self, doi: &str) -> Result<Option<Paper>, PaperError> {
        let doi = crate::stem::normalize_doi(doi)?;

        // DOI `/` separates path segments (Crossref takes them literally);
        // `?`, `#`, spaces inside a DOI and the mailto are percent-encoded.
        let mut url = url::Url::parse(&self.base_url)
            .map_err(|e| PaperError::InvalidInput(format!("bad CrossRef base_url: {e}")))?;
        url.path_segments_mut()
            .map_err(|_| PaperError::InvalidInput("CrossRef base_url cannot be a base".into()))?
            .pop_if_empty()
            .extend(std::iter::once("works").chain(doi.split('/')));
        if let Some(email) = &self.mailto {
            url.query_pairs_mut().append_pair("mailto", email);
        }

        let response = self.client.get(url).send().await?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        check_response(&response, "crossref")?;

        let body: CrDoiResponse = response
            .json()
            .await
            .map_err(|e| PaperError::ParseError(format!("Failed to parse CrossRef work: {}", e)))?;

        Ok(Some(self.cr_work_to_paper(body.message)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// One affiliation given by its identifier alone lost the caller the
    /// whole list of a hundred works (2026-12-24).
    #[tokio::test]
    async fn an_affiliation_without_a_name_does_not_cost_the_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {
                    "total-results": 2,
                    "items": [
                        {
                            "DOI": "10.1234/one",
                            "title": ["Placed by an identifier"],
                            "author": [{
                                "family": "Doe",
                                "affiliation": [
                                    {"id": [{"id": "https://ror.org/000", "id-type": "ROR"}]},
                                    {"name": "University of Two"}
                                ]
                            }]
                        },
                        {"DOI": "10.1234/two", "title": ["The other work"]}
                    ]
                }
            })))
            .mount(&server)
            .await;
        let crossref = CrossRefProvider::new(&CrossRefConfig {
            base_url: server.uri(),
            ..CrossRefConfig::default()
        })
        .unwrap();
        let query = SearchQuery {
            query: "bees".to_string(),
            search_type: SearchType::Keywords,
            max_results: 10,
            offset: 0,
            date_filter: None,
            sort_by: SortBy::default(),
            min_citations: None,
        };

        let found = crossref.search_by_query(&query).await.unwrap();

        assert_eq!(found.papers.len(), 2);
        assert_eq!(found.papers[0].authors[0].name, "Doe");
        assert_eq!(
            found.papers[0].authors[0].affiliations,
            ["University of Two"]
        );
    }
}
