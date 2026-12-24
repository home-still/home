//! Every provider of one process, built once.
//!
//! Rate limits and circuit breakers only work if every request to a provider
//! passes through the *same* limiter and breaker. A short-lived CLI
//! invocation builds one [`ProviderSet`] and exits; a long-lived process
//! (`hs-mcp`) must build it **once at startup** and keep it, handing the
//! `Arc`s to each request:
//!
//! ```ignore
//! // at startup
//! let providers = Arc::new(ProviderSet::new(&Config::load()?)?);
//!
//! // per request — nothing is constructed here
//! let all = providers.provider(&ProviderArg::All);
//! let hit = all.get_by_doi(doi).await?;
//! let refs = providers.references(doi).await?;          // same S2 limiter/breaker
//! let downloader = PaperDownloader::with_event_bus(
//!     storage, events, &config.download, providers.download_resolvers())?;
//! ```
//!
//! Building a set per request (what `make_provider` allowed) gives every
//! request a fresh limiter and a fresh, closed breaker, i.e. no rate limiting
//! and no circuit breaking at all.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;

use crate::cli::ProviderArg;
use crate::config::Config;
use crate::error::PaperError;
use crate::ports::provider::PaperProvider;
use crate::providers::arxiv::ArxivProvider;
use crate::providers::core::CoreProvider;
use crate::providers::crossref::CrossRefProvider;
use crate::providers::europe_pmc::EuropePmcProvider;
use crate::providers::openalex::{OpenAlexProvider, Unhurried};
use crate::providers::resilient::ResilientProvider;
use crate::providers::semantic_scholar::{
    CitationsOpts, CitationsResponse, ReferencesResponse, SemanticScholarProvider,
};
use crate::resilience::config::ResilienceConfig;
use crate::resilience::guard::Guard;
use crate::services::search::AggregateProvider;

/// How long one provider may take inside an aggregate fan-out.
pub const AGGREGATE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct ProviderSet {
    arxiv: Arc<dyn PaperProvider>,
    openalex: Arc<dyn PaperProvider>,
    semantic_scholar: Arc<dyn PaperProvider>,
    europe_pmc: Arc<dyn PaperProvider>,
    crossref: Arc<dyn PaperProvider>,
    core: Arc<dyn PaperProvider>,
    /// CORE answers only with an API key: it is a download resolver and an
    /// aggregate member only when one is configured.
    core_has_key: bool,
    /// The providers an aggregate fans out to (CORE only with a key).
    members: Vec<Arc<dyn PaperProvider>>,
    /// The same for a search nobody waits for: OpenAlex answers it as long
    /// as more is left of its allowance than is kept for people.
    members_unhurried: Vec<Arc<dyn PaperProvider>>,
    /// Semantic Scholar's citation-graph endpoints: the raw provider plus the
    /// *same* guard the search/DOI wrapper above uses.
    s2_graph: Arc<SemanticScholarProvider>,
    s2_guard: Arc<Guard>,
    aggregate: Arc<AggregateProvider>,
}

impl ProviderSet {
    /// Build every provider, its rate limiter and its circuit breaker. Fails
    /// on the first provider that cannot be built (bad URL, zero interval …)
    /// rather than starting with a silently smaller set.
    pub fn new(config: &Config) -> anyhow::Result<Self> {
        config.validate()?;
        let p = &config.providers;
        let r = &config.resilience;

        let arxiv = guarded(
            "arxiv",
            Arc::new(ArxivProvider::new(&p.arxiv).context("arXiv")?),
            p.arxiv.rate_limit_interval_ms,
            r,
        )?;
        let openalex_itself = Arc::new(OpenAlexProvider::new(&p.openalex).context("OpenAlex")?);
        let openalex = guarded(
            "openalex",
            openalex_itself.clone(),
            p.openalex.rate_limit_interval_ms,
            r,
        )?;
        let europe_pmc = guarded(
            "europe_pmc",
            Arc::new(EuropePmcProvider::new(&p.europe_pmc).context("Europe PMC")?),
            p.europe_pmc.rate_limit_interval_ms,
            r,
        )?;
        let crossref = guarded(
            "crossref",
            Arc::new(CrossRefProvider::new(&p.crossref).context("CrossRef")?),
            p.crossref.rate_limit_interval_ms,
            r,
        )?;
        let core = guarded(
            "core",
            Arc::new(CoreProvider::new(&p.core).context("CORE")?),
            p.core.rate_limit_interval_ms,
            r,
        )?;

        let s2_graph = Arc::new(
            SemanticScholarProvider::new(&p.semantic_scholar).context("Semantic Scholar")?,
        );
        let s2_guard = Arc::new(Guard::new(
            "semantic_scholar",
            Duration::from_millis(p.semantic_scholar.rate_limit_interval_ms),
            r,
        )?);
        let semantic_scholar: Arc<dyn PaperProvider> =
            Arc::new(ResilientProvider::new(s2_graph.clone(), s2_guard.clone()));

        let core_has_key = p.core.api_key.is_some();
        let mut members = vec![
            arxiv.clone(),
            openalex.clone(),
            semantic_scholar.clone(),
            europe_pmc.clone(),
            crossref.clone(),
        ];
        if core_has_key {
            members.push(core.clone());
        } else {
            tracing::info!("CORE provider disabled: no paper.providers.core.api_key");
        }
        let unhurried: Arc<dyn PaperProvider> =
            Arc::new(Unhurried::new(openalex.clone(), openalex_itself));
        let members_unhurried = members
            .iter()
            .map(|member| {
                if Arc::ptr_eq(member, &openalex) {
                    unhurried.clone()
                } else {
                    member.clone()
                }
            })
            .collect();
        let aggregate = Arc::new(AggregateProvider::new(members.clone(), AGGREGATE_TIMEOUT));

        Ok(Self {
            arxiv,
            openalex,
            semantic_scholar,
            europe_pmc,
            crossref,
            core,
            core_has_key,
            members,
            members_unhurried,
            s2_graph,
            s2_guard,
            aggregate,
        })
    }

    /// The shared instance behind `which`. Repeated calls return the same
    /// `Arc` (same limiter, same breaker).
    pub fn provider(&self, which: &ProviderArg) -> Arc<dyn PaperProvider> {
        match which {
            ProviderArg::Arxiv => self.arxiv.clone(),
            ProviderArg::OpenAlex => self.openalex.clone(),
            ProviderArg::SemanticScholar => self.semantic_scholar.clone(),
            ProviderArg::EuropePmc => self.europe_pmc.clone(),
            ProviderArg::CrossRef => self.crossref.clone(),
            ProviderArg::Core => self.core.clone(),
            ProviderArg::All => self.aggregate.clone(),
        }
    }

    /// A fresh aggregate over the *shared* members, for a caller that wants
    /// its own progress callback (`AggregateProvider::on_provider_done`).
    /// Limiter and breaker state stay shared; only the callback is private.
    pub fn aggregate(&self) -> AggregateProvider {
        AggregateProvider::new(self.members.clone(), AGGREGATE_TIMEOUT)
    }

    /// The shared members for one search. When `somebody_waits` for it,
    /// OpenAlex is asked as long as it answers at all; otherwise the last of
    /// its allowance is left alone ([`Unhurried`]). A caller who waits no
    /// longer than `wait` says so ([`AggregateProvider::waiting`]).
    pub fn aggregate_for(&self, somebody_waits: bool, wait: Option<Duration>) -> AggregateProvider {
        let members = if somebody_waits {
            &self.members
        } else {
            &self.members_unhurried
        };
        match wait {
            Some(wait) => AggregateProvider::waiting(members.clone(), wait),
            None => AggregateProvider::new(members.clone(), AGGREGATE_TIMEOUT),
        }
    }

    /// Providers consulted, in order, to find a PDF URL for a DOI:
    /// Semantic Scholar, Europe PMC, CORE (only with an API key), OpenAlex,
    /// CrossRef. Pass to `PaperDownloader::with_event_bus`.
    pub fn download_resolvers(&self) -> Vec<Arc<dyn PaperProvider>> {
        let mut resolvers = vec![self.semantic_scholar.clone(), self.europe_pmc.clone()];
        if self.core_has_key {
            resolvers.push(self.core.clone());
        }
        resolvers.push(self.openalex.clone());
        resolvers.push(self.crossref.clone());
        resolvers
    }

    /// Semantic Scholar reference list, under the same guard as its search.
    pub async fn references(&self, doi: &str) -> Result<ReferencesResponse, PaperError> {
        self.s2_guard.run(|| self.s2_graph.references(doi)).await
    }

    /// Semantic Scholar citing papers. Each page request runs under the same
    /// guard as its search (limiter, breaker, retry), not the call as a whole.
    pub async fn citations(
        &self,
        doi: &str,
        opts: CitationsOpts,
    ) -> Result<CitationsResponse, PaperError> {
        self.s2_graph.citations(doi, opts, &self.s2_guard).await
    }
}

fn guarded(
    name: &'static str,
    inner: Arc<dyn PaperProvider>,
    rate_limit_ms: u64,
    resilience: &ResilienceConfig,
) -> anyhow::Result<Arc<dyn PaperProvider>> {
    let guard = Arc::new(Guard::new(
        name,
        Duration::from_millis(rate_limit_ms),
        resilience,
    )?);
    Ok(Arc::new(ResilientProvider::new(inner, guard)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SearchQuery;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn the_same_arc_comes_back_every_time() {
        let set = ProviderSet::new(&Config::default()).unwrap();
        for arg in [
            ProviderArg::Arxiv,
            ProviderArg::OpenAlex,
            ProviderArg::SemanticScholar,
            ProviderArg::EuropePmc,
            ProviderArg::CrossRef,
            ProviderArg::Core,
            ProviderArg::All,
        ] {
            assert!(
                Arc::ptr_eq(&set.provider(&arg), &set.provider(&arg)),
                "{arg:?} was rebuilt between calls"
            );
        }
    }

    #[test]
    fn a_fresh_aggregate_reuses_the_shared_members() {
        let set = ProviderSet::new(&Config::default()).unwrap();
        assert_eq!(set.aggregate().provider_count(), 5, "keyless CORE sits out");
        // Same members, so same guards: the `Arc` strong count rises when an
        // aggregate holds them and falls when it is dropped.
        let before = Arc::strong_count(&set.arxiv);
        let agg = set.aggregate();
        assert_eq!(Arc::strong_count(&set.arxiv), before + 1);
        drop(agg);
        assert_eq!(Arc::strong_count(&set.arxiv), before);
    }

    #[test]
    fn core_is_a_download_resolver_only_with_an_api_key() {
        let mut config = Config::default();
        let names = |set: &ProviderSet| -> Vec<&'static str> {
            set.download_resolvers().iter().map(|p| p.name()).collect()
        };
        assert_eq!(
            names(&ProviderSet::new(&config).unwrap()),
            ["semantic_scholar", "europe_pmc", "openalex", "crossref"]
        );
        config.providers.core.api_key = Some("key".into());
        assert_eq!(
            names(&ProviderSet::new(&config).unwrap()),
            [
                "semantic_scholar",
                "europe_pmc",
                "core",
                "openalex",
                "crossref"
            ]
        );
    }

    /// An aggregate search over a set whose providers all answer 503 from one
    /// mock server; returns the failed provider names and the request paths.
    async fn aggregate_search_against_a_down_server(
        core_key: Option<&str>,
    ) -> (Vec<String>, Vec<String>) {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let mut config = Config::default();
        let p = &mut config.providers;
        p.arxiv.base_url = server.uri();
        p.openalex.base_url = server.uri();
        p.semantic_scholar.base_url = server.uri();
        p.europe_pmc.base_url = server.uri();
        p.crossref.base_url = server.uri();
        p.core.base_url = server.uri();
        p.core.api_key = core_key.map(String::from);
        p.arxiv.rate_limit_interval_ms = 1;
        p.openalex.rate_limit_interval_ms = 1;
        p.semantic_scholar.rate_limit_interval_ms = 1;
        p.europe_pmc.rate_limit_interval_ms = 1;
        p.crossref.rate_limit_interval_ms = 1;
        p.core.rate_limit_interval_ms = 1;
        config.resilience.retry_max_attempts = 0;
        let set = ProviderSet::new(&config).unwrap();

        let query = SearchQuery {
            query: "transformers".into(),
            search_type: crate::models::SearchType::Keywords,
            max_results: 5,
            offset: 0,
            date_filter: None,
            sort_by: crate::models::SortBy::Relevance,
            min_citations: None,
        };
        let failed = match set
            .provider(&ProviderArg::All)
            .search_by_query(&query)
            .await
        {
            Err(PaperError::ProvidersFailed { failures, .. }) => {
                failures.into_iter().map(|f| f.provider).collect()
            }
            other => panic!("every provider is down, got {other:?}"),
        };
        let paths = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| r.url.path().to_string())
            .collect();
        (failed, paths)
    }

    #[tokio::test]
    async fn a_keyless_core_is_neither_asked_nor_reported_as_failed() {
        let (failed, paths) = aggregate_search_against_a_down_server(None).await;
        assert!(!failed.iter().any(|n| n == "core"), "{failed:?}");
        assert_eq!(failed.len(), 5, "{failed:?}");
        assert!(
            !paths.iter().any(|p| p.starts_with("/v3/")),
            "CORE was queried without a key: {paths:?}"
        );
    }

    #[tokio::test]
    async fn core_joins_the_aggregate_when_a_key_is_configured() {
        let (failed, paths) = aggregate_search_against_a_down_server(Some("key")).await;
        assert!(failed.iter().any(|n| n == "core"), "{failed:?}");
        assert!(paths.iter().any(|p| p.starts_with("/v3/")), "{paths:?}");
    }

    /// An OpenAlex that says of its allowance what `left` holds then, and
    /// refuses a search it no longer pays for the way the real one does. The
    /// other providers are down.
    async fn openalex_with(left: Arc<std::sync::atomic::AtomicU64>, renewed_in: u64) -> MockServer {
        use std::sync::atomic::Ordering;
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::path_regex("^/openalex/works.*"))
            .respond_with(move |request: &wiremock::Request| {
                let is_search = request.url.path() == "/openalex/works";
                let left = left.load(Ordering::SeqCst);
                let (status, body) = match (is_search, left >= 10) {
                    (true, false) => (429, serde_json::json!({"reason": "daily_budget"})),
                    (true, true) => (
                        200,
                        serde_json::json!({
                            "meta": {"count": 1, "per_page": 5, "page": 1},
                            "results": [{"id": "W1", "display_name": "A paper on honey bees"}]
                        }),
                    ),
                    (false, _) if request.url.path().ends_with("too-fast") => {
                        (429, serde_json::json!({}))
                    }
                    (false, _) => (200, serde_json::json!({"id": "W1", "display_name": "One"})),
                };
                ResponseTemplate::new(status)
                    .insert_header("X-RateLimit-Limit", "10000")
                    .insert_header("X-RateLimit-Remaining", left.to_string())
                    .insert_header("X-RateLimit-Prepaid-Remaining-USD", "0")
                    .insert_header("X-RateLimit-Onetime-Remaining", "0")
                    .insert_header("X-RateLimit-Reset", renewed_in.to_string())
                    .insert_header("Retry-After", renewed_in.to_string())
                    .set_body_json(body)
            })
            .mount(&server)
            .await;
        server
    }

    fn set_asking_openalex_at(server: &MockServer) -> ProviderSet {
        let mut config = Config::default();
        let p = &mut config.providers;
        for (base_url, interval_ms) in [
            (&mut p.arxiv.base_url, &mut p.arxiv.rate_limit_interval_ms),
            (
                &mut p.semantic_scholar.base_url,
                &mut p.semantic_scholar.rate_limit_interval_ms,
            ),
            (
                &mut p.europe_pmc.base_url,
                &mut p.europe_pmc.rate_limit_interval_ms,
            ),
            (
                &mut p.crossref.base_url,
                &mut p.crossref.rate_limit_interval_ms,
            ),
        ] {
            *base_url = format!("{}/down", server.uri());
            *interval_ms = 1;
        }
        p.openalex.base_url = format!("{}/openalex", server.uri());
        p.openalex.rate_limit_interval_ms = 1;
        config.resilience.retry_max_attempts = 0;
        config.resilience.cb_failure_threshold = 2;
        ProviderSet::new(&config).unwrap()
    }

    fn on_bees() -> SearchQuery {
        SearchQuery {
            query: "honey bees".into(),
            search_type: crate::models::SearchType::Keywords,
            max_results: 5,
            offset: 0,
            date_filter: None,
            sort_by: crate::models::SortBy::Relevance,
            min_citations: None,
        }
    }

    /// What OpenAlex failed with in a search of all, or `None` when it answered.
    async fn openalex_failure(set: &ProviderSet, somebody_waits: bool) -> Option<String> {
        let failures = match set
            .aggregate_for(somebody_waits, None)
            .search_by_query(&on_bees())
            .await
        {
            Ok(found) => found.provider_failures,
            Err(PaperError::ProvidersFailed { failures, .. }) => failures,
            Err(other) => panic!("{other}"),
        };
        failures
            .into_iter()
            .find(|failure| failure.provider == "openalex")
            .map(|failure| failure.error)
    }

    async fn searches_that_reached(server: &MockServer) -> usize {
        let requests = server.received_requests().await.unwrap();
        requests
            .iter()
            .filter(|request| request.url.path() == "/openalex/works")
            .count()
    }

    #[tokio::test]
    async fn the_last_of_openalexs_allowance_is_left_to_whoever_waits() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let left = Arc::new(AtomicU64::new(2010));
        let server = openalex_with(left.clone(), 3600).await;
        let set = set_asking_openalex_at(&server);

        // A fifth of 10,000 credits is kept: above it anybody is answered.
        assert_eq!(openalex_failure(&set, false).await, None);
        left.store(2000, Ordering::SeqCst);
        assert_eq!(openalex_failure(&set, false).await, None, "not known yet");
        let asked = searches_that_reached(&server).await;

        let refused = openalex_failure(&set, false).await.expect("kept");
        assert!(
            refused.contains("somebody_waits") && refused.contains("in 60 min"),
            "{refused}"
        );
        assert_eq!(
            searches_that_reached(&server).await,
            asked,
            "not even asked"
        );
        for _ in 0..3 {
            assert_eq!(openalex_failure(&set, true).await, None);
        }
        assert_eq!(searches_that_reached(&server).await, asked + 3);
    }

    #[tokio::test]
    async fn a_spent_allowance_stops_searches_until_it_is_renewed_and_nothing_else() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let left = Arc::new(AtomicU64::new(0));
        let server = openalex_with(left.clone(), 2).await;
        let set = set_asking_openalex_at(&server);

        // The first search learns it, the others are answered without asking,
        // more of them than the two failures that open the circuit breaker.
        for _ in 0..4 {
            let refused = openalex_failure(&set, true).await.expect("used up");
            assert!(refused.contains("used up"), "{refused}");
        }
        assert_eq!(searches_that_reached(&server).await, 1);
        // A lookup by DOI costs nothing and goes on.
        let one = set.provider(&ProviderArg::OpenAlex);
        assert!(one.get_by_doi("10.1234/one").await.unwrap().is_some());
        // One that is refused was asked too fast, whatever is left of the day.
        assert!(matches!(
            one.get_by_doi("10.1234/too-fast").await,
            Err(PaperError::RateLimited { .. })
        ));

        left.store(10_000, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(2100)).await;
        assert_eq!(openalex_failure(&set, true).await, None, "renewed");
    }

    #[test]
    fn an_invalid_config_is_an_error_not_a_smaller_set() {
        let mut config = Config::default();
        config.providers.crossref.rate_limit_interval_ms = 0;
        assert!(ProviderSet::new(&config).is_err());
    }

    #[tokio::test]
    async fn search_lookup_and_citation_graph_calls_share_one_breaker() {
        // A Semantic Scholar that is down. Two failures anywhere (one DOI
        // lookup, one reference fetch) open the breaker for *every* path to
        // it; the following calls never reach the server.
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let mut config = Config::default();
        config.providers.semantic_scholar.base_url = server.uri();
        config.providers.semantic_scholar.rate_limit_interval_ms = 1;
        config.resilience.cb_failure_threshold = 2;
        config.resilience.retry_max_attempts = 0;
        let set = ProviderSet::new(&config).unwrap();
        let s2 = set.provider(&ProviderArg::SemanticScholar);

        assert!(matches!(
            s2.get_by_doi("10.1/a").await,
            Err(PaperError::ProviderUnavailable(_))
        ));
        assert!(matches!(
            set.references("10.1/a").await,
            Err(PaperError::ProviderUnavailable(_))
        ));

        assert!(matches!(
            s2.get_by_doi("10.1/a").await,
            Err(PaperError::CircuitBreakerOpen(_))
        ));
        assert!(matches!(
            set.references("10.1/a").await,
            Err(PaperError::CircuitBreakerOpen(_))
        ));
        assert!(matches!(
            set.citations("10.1/a", CitationsOpts::default()).await,
            Err(PaperError::CircuitBreakerOpen(_))
        ));
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "open breaker must stop traffic to the provider"
        );
    }
}
