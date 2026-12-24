use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::NaiveDate;
use reqwest::Client;
use serde::Deserialize;

use crate::config::EuropePmcConfig;
use crate::error::PaperError;
use crate::models::{Author, Paper, SearchQuery, SearchResult, SearchType, SortBy};
use crate::ports::provider::PaperProvider;
use crate::providers::response::check_response;

#[derive(Debug, Deserialize)]
struct EpmcResponse {
    #[serde(rename = "hitCount")]
    hit_count: usize,
    #[serde(rename = "resultList")]
    result_list: EpmcResultList,
}

#[derive(Debug, Deserialize)]
struct EpmcResultList {
    result: Vec<EpmcWork>,
}

#[derive(Debug, Deserialize)]
struct EpmcWork {
    id: String,
    title: Option<String>,
    #[serde(rename = "authorString")]
    author_string: Option<String>,
    #[serde(rename = "abstractText")]
    abstract_text: Option<String>,
    doi: Option<String>,
    #[serde(rename = "firstPublicationDate")]
    first_publication_date: Option<String>,
    #[serde(rename = "citedByCount")]
    cited_by_count: Option<u64>,
    #[serde(rename = "fullTextUrlList")]
    full_text_url_list: Option<EpmcFullTextUrlList>,
}

#[derive(Debug, Deserialize)]
struct EpmcFullTextUrlList {
    #[serde(rename = "fullTextUrl")]
    full_text_url: Vec<EpmcFullTextUrl>,
}

#[derive(Debug, Deserialize)]
struct EpmcFullTextUrl {
    #[serde(rename = "documentStyle")]
    document_style: Option<String>,
    #[allow(dead_code)]
    availability: Option<String>,
    url: String,
}

/// How much more a paper counts that says the query word for word than one
/// that holds its words.
const WORD_FOR_WORD_WEIGHT: u32 = 100;

pub struct EuropePmcProvider {
    client: Client,
    base_url: String,
}

impl EuropePmcProvider {
    pub fn new(config: &EuropePmcConfig) -> Result<Self> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            .build()
            .context("Failed to build HTTP client")?;

        Ok(Self {
            client,
            base_url: config.base_url.clone(),
        })
    }

    fn epmc_work_to_paper(&self, work: EpmcWork) -> Paper {
        let authors = work
            .author_string
            .map(|s| {
                s.split(", ")
                    .map(|name| Author {
                        name: name.trim_end_matches('.').to_string(),
                        affiliations: vec![],
                    })
                    .collect()
            })
            .unwrap_or_default();

        let publication_date = work
            .first_publication_date
            .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok());

        let mut download_urls = Vec::new();
        if let Some(url_list) = work.full_text_url_list {
            for entry in url_list.full_text_url {
                if entry.document_style.as_deref() == Some("pdf") {
                    download_urls.push(entry.url);
                }
            }
        }

        Paper {
            id: work.id,
            title: work.title.unwrap_or_default(),
            authors,
            abstract_text: work.abstract_text,
            publication_date,
            doi: work.doi,
            download_urls,
            cited_by_count: work.cited_by_count,
            source: String::from("europe_pmc"),
        }
    }

    fn build_search_url(&self, query: &SearchQuery) -> Result<String, PaperError> {
        let search_query = match query.search_type {
            SearchType::Title => format!(
                "TITLE:\"{}\"",
                super::query_utils::escape_phrase(&query.query)
            ),
            SearchType::Author => format!(
                "AUTH:\"{}\"",
                super::query_utils::escape_phrase(&query.query)
            ),
            // Without a weight the words put the paper of that very title
            // behind a hundred others.
            _ if super::query_utils::is_plain(&query.query) => super::query_utils::every_word(
                &query.query,
                |said| format!("\"{said}\"^{WORD_FOR_WORD_WEIGHT}"),
                str::to_string,
            )?,
            _ => query.query.clone(),
        };

        let search_query = if let Some(ref df) = query.date_filter {
            let from = df
                .after
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "1900-01-01".to_string());
            let to = df
                .before
                .map(|d| {
                    let inclusive = d - chrono::Duration::days(1);
                    inclusive.format("%Y-%m-%d").to_string()
                })
                .unwrap_or_else(|| "2999-12-31".to_string());
            // Parenthesised: `a OR b FIRST_PDATE:[…]` filters only `b`.
            format!("({search_query}) AND FIRST_PDATE:[{from} TO {to}]")
        } else {
            search_query
        };

        let page_size = query.max_results.min(100);

        let sort_param = match query.sort_by {
            SortBy::Date => "&sort=P_PDATE_D+desc",
            SortBy::Citations => "&sort=CITED+desc",
            SortBy::Relevance => "",
        };

        let encoded: String =
            url::form_urlencoded::byte_serialize(search_query.as_bytes()).collect();

        Ok(format!("{}/webservices/rest/search?query={}&format=json&resultType=core&pageSize={}&cursorMark=*{}",
          self.base_url, encoded, page_size, sort_param
        ))
    }
}

#[async_trait]
impl PaperProvider for EuropePmcProvider {
    fn name(&self) -> &'static str {
        "europe_pmc"
    }

    fn priority(&self) -> u8 {
        75
    }

    fn supported_search_types(&self) -> Vec<SearchType> {
        vec![
            SearchType::Keywords,
            SearchType::Title,
            SearchType::Author,
            SearchType::DOI,
        ]
    }

    fn supports_offset(&self) -> bool {
        false
    }

    async fn search_by_query(&self, query: &SearchQuery) -> Result<SearchResult, PaperError> {
        // Europe PMC pages by an opaque `cursorMark` (it has no offset or
        // page parameter), and this provider always requests the first
        // page. Answering an offset query with page one would repeat
        // results as if they were the next page.
        if query.offset > 0 {
            return Err(PaperError::InvalidInput(
                "Europe PMC does not support offset pagination (it pages by cursor); use offset 0"
                    .into(),
            ));
        }
        let url = self.build_search_url(query)?;
        let response = self.client.get(&url).send().await?;

        check_response(&response, "europe_pmc")?;

        let body: EpmcResponse = response.json().await.map_err(|e| {
            PaperError::ParseError(format!("Failed to parse Europe PMC response: {}", e))
        })?;

        let papers: Vec<Paper> = body
            .result_list
            .result
            .into_iter()
            .map(|w| self.epmc_work_to_paper(w))
            .collect();

        Ok(SearchResult {
            papers,
            total_results: body.hit_count,
            // No offset to hand back: the next page needs Europe PMC's cursor.
            next_offset: None,
            provider: String::from("europe_pmc"),
            provider_failures: Vec::new(),
        })
    }

    async fn get_by_doi(&self, doi: &str) -> Result<Option<Paper>, PaperError> {
        let doi = crate::stem::normalize_doi(doi)?;

        // A Lucene phrase: quoting keeps `:`, `(`, spaces and friends inside
        // a DOI from being parsed as query syntax; the whole query is then
        // percent-encoded by the URL builder.
        let phrase = format!("DOI:\"{}\"", super::query_utils::escape_phrase(&doi));
        let mut url = url::Url::parse(&self.base_url)
            .map_err(|e| PaperError::InvalidInput(format!("bad Europe PMC base_url: {e}")))?;
        url.path_segments_mut()
            .map_err(|_| PaperError::InvalidInput("Europe PMC base_url cannot be a base".into()))?
            .pop_if_empty()
            .extend(["webservices", "rest", "search"]);
        url.query_pairs_mut()
            .append_pair("query", &phrase)
            .append_pair("format", "json")
            .append_pair("resultType", "core");

        let response = self.client.get(url).send().await?;

        check_response(&response, "europe_pmc")?;

        let body: EpmcResponse = response.json().await.map_err(|e| {
            PaperError::ParseError(format!("Failed to parse Europe PMC response: {}", e))
        })?;

        Ok(body
            .result_list
            .result
            .into_iter()
            .next()
            .map(|w| self.epmc_work_to_paper(w)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_offset_is_refused_rather_than_answered_with_page_one() {
        // Unreachable base URL: the refusal must come before any request.
        let config = EuropePmcConfig {
            base_url: "http://127.0.0.1:1".to_string(),
            ..EuropePmcConfig::default()
        };
        let provider = EuropePmcProvider::new(&config).unwrap();
        let query = SearchQuery {
            query: "crispr".to_string(),
            search_type: SearchType::Keywords,
            max_results: 10,
            offset: 10,
            date_filter: None,
            sort_by: SortBy::default(),
            min_citations: None,
        };
        let err = provider.search_by_query(&query).await.unwrap_err();
        assert!(matches!(err, PaperError::InvalidInput(_)), "{err:?}");
    }

    /// The `query` Europe PMC would be sent.
    fn sent(search_type: SearchType, text: &str, dates: Option<&str>) -> String {
        let provider = EuropePmcProvider::new(&EuropePmcConfig::default()).unwrap();
        let query = SearchQuery {
            query: text.to_string(),
            search_type,
            max_results: 10,
            offset: 0,
            date_filter: dates.map(|text| crate::models::DateFilter::parse(text).unwrap()),
            sort_by: SortBy::default(),
            min_citations: None,
        };
        let url = url::Url::parse(&provider.build_search_url(&query).unwrap()).unwrap();
        let sent = url
            .query_pairs()
            .find(|(key, _)| key == "query")
            .map(|(_, value)| value.into_owned());
        sent.expect("a search always sends a query")
    }

    #[test]
    fn plain_words_are_words_and_an_expression_goes_as_it_is_written() {
        assert_eq!(
            sent(SearchType::Keywords, "naps and memory", None),
            "\"naps and memory\"^100 OR (naps AND memory)"
        );
        assert_eq!(
            sent(SearchType::Keywords, "naps OR \"slow sleep\"", None),
            "naps OR \"slow sleep\""
        );
        assert_eq!(
            sent(SearchType::Title, "naps and memory", None),
            "TITLE:\"naps and memory\""
        );
    }

    #[test]
    fn the_dates_bind_the_whole_expression_not_just_its_last_term() {
        // `sleep OR honeybee FIRST_PDATE:[…]` found 1,980,194 works where
        // 91,309 are of those dates (2026-12-24).
        assert_eq!(
            sent(SearchType::Keywords, "sleep OR honeybee", Some(">=2026-01")),
            "(sleep OR honeybee) AND FIRST_PDATE:[2026-01-01 TO 2999-12-31]"
        );
    }

    #[test]
    fn europe_pmc_reports_that_it_cannot_page_by_offset() {
        let provider = EuropePmcProvider::new(&EuropePmcConfig::default()).unwrap();
        assert!(!provider.supports_offset());
    }
}
