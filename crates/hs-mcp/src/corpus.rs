//! The stored files as the dashboard shows them.
//!
//! An open `hs status` asks for a page every few seconds. Reading it all for each page cost 29 s,
//! 22,000 requests and 130 MB on 21,614 catalog rows (2026-12-24), without an end while the window
//! stood open. So each prefix is listed once, a catalog row is fetched when it is new or changed,
//! and one reading serves the pages of half a minute.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use hs_common::catalog::{CatalogEntry, CatalogRows, ConversionMeta};
use hs_common::status::{
    build_history, pipeline_counts, unconverted_stems, FailedConversions, HistoryEvent,
    PipelineCounts, UnconvertedStems,
};
use hs_common::storage::Storage;
use hs_common::stores::DocumentLayout;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// How long one reading serves. A page used to show what was read half a minute before.
const READ_ANEW_AFTER: Duration = Duration::from_secs(30);

/// How many of the latest pipeline events the dashboard shows.
pub(crate) const HISTORY_LIMIT: usize = 20;

/// Reads the corpus for whoever asks: two that ask at once are given the same reading.
#[derive(Default)]
pub(crate) struct CorpusReader {
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    rows: CatalogRows<CatalogEntry>,
    last: Option<(Instant, Arc<Corpus>)>,
}

/// One reading of a store's files.
pub(crate) struct Corpus {
    /// Files by kind, the rows that failed or were left out of the index, and the inbox. What the
    /// services say is filled in by the page.
    pub(crate) counts: PipelineCounts,
    pub(crate) unconverted: UnconvertedStems,
    /// The latest pipeline events, newest first.
    pub(crate) history: Vec<HistoryEvent>,
    /// The same with the backfill rows of `catalog_repair` among them.
    pub(crate) history_with_repairs: Vec<HistoryEvent>,
}

impl CorpusReader {
    /// The corpus as it stands, or as it stood half a minute ago. A listing or a row that cannot be
    /// read is an error: a part of the corpus would read as a smaller one.
    pub(crate) async fn read(
        &self,
        storage: &dyn Storage,
        layout: &DocumentLayout,
    ) -> anyhow::Result<Arc<Corpus>> {
        let mut kept = self.kept.lock().await;
        if let Some((at, corpus)) = &kept.last {
            if at.elapsed() < READ_ANEW_AFTER {
                return Ok(Arc::clone(corpus));
            }
        }
        kept.last = None;
        let rows = &mut kept.rows;
        let (papers, markdown, ()) = tokio::try_join!(
            listed(storage, &layout.source_prefix),
            listed(storage, &layout.markdown_prefix),
            async {
                rows.read_again(storage, &layout.catalog_prefix, what_is_shown)
                    .await
                    .context("reading the catalog failed")
            },
        )?;
        let corpus = Arc::new(Corpus::of(&papers, &markdown, rows, &layout.source_prefix));
        kept.last = Some((Instant::now(), Arc::clone(&corpus)));
        Ok(corpus)
    }
}

async fn listed(
    storage: &dyn Storage,
    prefix: &str,
) -> anyhow::Result<Vec<hs_common::storage::ObjectMeta>> {
    storage
        .list(prefix)
        .await
        .with_context(|| format!("listing {prefix:?} failed"))
}

/// A catalog row without its abstract, authors, addresses and page offsets, which no page shows and
/// which are most of it.
fn what_is_shown(row: CatalogEntry) -> CatalogEntry {
    CatalogEntry {
        title: row.title,
        downloaded_at: row.downloaded_at,
        file_size_bytes: row.file_size_bytes,
        conversion: row.conversion.map(|conversion| ConversionMeta {
            pages: Vec::new(),
            attempts_log: Vec::new(),
            ..conversion
        }),
        conversion_failed: row.conversion_failed,
        embedding: row.embedding,
        embedding_skip: row.embedding_skip,
        repair: row.repair,
        ..Default::default()
    }
}

impl Corpus {
    fn of(
        papers: &[hs_common::storage::ObjectMeta],
        markdown: &[hs_common::storage::ObjectMeta],
        rows: &CatalogRows<CatalogEntry>,
        source_prefix: &str,
    ) -> Self {
        let failed = || {
            rows.iter()
                .filter_map(|(stem, row)| Some((stem, row.conversion_failed.as_ref()?)))
        };
        let given_up: HashSet<&str> = failed().map(|(stem, _)| stem).collect();
        let mut counts = pipeline_counts(papers, markdown, rows.len() as u64);
        // Left out of the denominator of the embedded percentage.
        counts.embedding_skipped = Some(
            rows.iter()
                .filter(|(_, row)| row.embedding_skip.is_some())
                .count() as u64,
        );
        counts.failed_conversions = Some(FailedConversions::tally(
            failed().map(|(_, failure)| failure.reason.as_str()),
            hs_scribe::classify::stamp_kind,
        ));
        counts.inbox_pending = Some(waiting_in_the_inbox(papers, source_prefix));
        Self {
            counts,
            unconverted: unconverted_stems(papers, markdown, &given_up),
            history: build_history(rows.iter(), HISTORY_LIMIT, false),
            history_with_repairs: build_history(rows.iter(), HISTORY_LIMIT, true),
        }
    }
}

/// Files in `manually_downloaded/` that the next sweep will take in, by the sweeper's own rule.
fn waiting_in_the_inbox(papers: &[hs_common::storage::ObjectMeta], source_prefix: &str) -> u64 {
    let inbox = format!(
        "{}/manually_downloaded/",
        source_prefix.trim_end_matches('/')
    );
    papers
        .iter()
        .filter(|object| object.key.starts_with(&inbox))
        .filter(|object| {
            let name = object.key.rsplit('/').next().unwrap_or("");
            hs_common::inbox::is_inbox_candidate_filename(name)
        })
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::FaultyStorage;
    use hs_common::catalog::{ConversionFailure, EmbeddingSkip, PageOffset};

    async fn put_row(storage: &FaultyStorage, stem: &str, row: &CatalogEntry) {
        let yaml = serde_yaml_ng::to_string(row).unwrap();
        storage
            .put(&format!("catalog/{stem}.yaml"), yaml.into_bytes())
            .await
            .unwrap();
    }

    fn converted(title: &str, at: &str) -> CatalogEntry {
        CatalogEntry {
            title: Some(title.into()),
            abstract_text: Some("long".repeat(500)),
            conversion: Some(ConversionMeta {
                server: "scribe-vlm".into(),
                duration_secs: 4.0,
                total_pages: 2,
                converted_at: at.into(),
                pages: vec![PageOffset {
                    page: 1,
                    char_start: 0,
                    char_end: 9,
                }],
                converted_by: None,
                attempts_log: Vec::new(),
            }),
            ..Default::default()
        }
    }

    /// Two papers, one of them converted; a third that failed; one file in the inbox.
    async fn small_corpus() -> Arc<FaultyStorage> {
        let storage = FaultyStorage::new();
        for key in [
            "papers/on/one.pdf",
            "papers/tw/two.html",
            "papers/th/three.pdf",
            "papers/manually_downloaded/new.pdf",
            "papers/manually_downloaded/new.pdf.part",
            "markdown/on/one.md",
        ] {
            storage.put(key, b"bytes".to_vec()).await.unwrap();
        }
        put_row(&storage, "one", &converted("One", "2026-12-24T08:00:00Z")).await;
        let two = CatalogEntry {
            embedding_skip: Some(EmbeddingSkip {
                reason: "zero_chunks_or_empty".into(),
                at: "2026-12-24T07:00:00Z".into(),
            }),
            ..Default::default()
        };
        put_row(&storage, "two", &two).await;
        let three = CatalogEntry {
            conversion_failed: Some(ConversionFailure {
                reason: "paywall_html".into(),
                at: "2026-12-24T07:30:00Z".into(),
                attempts: 1,
                attempts_log: Vec::new(),
            }),
            ..Default::default()
        };
        put_row(&storage, "three", &three).await;
        storage
    }

    fn academic() -> DocumentLayout {
        use hs_common::stores::{Stores, ACADEMIC, PERSONAL_PREFIX_DEFAULT};
        let stores = Stores::with_personal_prefix(PERSONAL_PREFIX_DEFAULT).unwrap();
        stores.documents(ACADEMIC).unwrap().1.clone()
    }

    async fn half_a_minute_later(reader: &CorpusReader) {
        if let Some((at, _)) = &mut reader.kept.lock().await.last {
            *at -= READ_ANEW_AFTER;
        }
    }

    #[tokio::test]
    async fn a_reading_counts_the_files_the_failures_and_the_inbox() {
        let storage = small_corpus().await;
        let reader = CorpusReader::default();
        let corpus = reader.read(&*storage, &academic()).await.unwrap();

        let counts = &corpus.counts;
        assert_eq!((counts.pdfs, counts.htmls, counts.markdown), (3, 1, 1));
        assert_eq!((counts.catalog_entries, counts.inbox_pending), (3, Some(1)));
        assert_eq!(counts.embedding_skipped, Some(1));
        let failed = counts.failed_conversions.as_ref().unwrap();
        assert_eq!(failed.reasons[0].reason, "paywall_html");
        assert_eq!(
            (corpus.unconverted.all, corpus.unconverted.unstamped),
            (2, 1)
        );
        assert_eq!(corpus.history[0].name, "One");
    }

    #[tokio::test]
    async fn the_pages_of_half_a_minute_cost_one_reading_and_the_next_only_what_changed() {
        let storage = small_corpus().await;
        let (reader, academic) = (CorpusReader::default(), academic());
        reader.read(&*storage, &academic).await.unwrap();
        assert_eq!(storage.asked(), (3, 3), "each row and each prefix once");

        for _ in 0..5 {
            reader.read(&*storage, &academic).await.unwrap();
        }
        assert_eq!(storage.asked(), (0, 0));

        put_row(&storage, "two", &converted("Two", "2026-12-24T08:15:00Z")).await;
        half_a_minute_later(&reader).await;
        let corpus = reader.read(&*storage, &academic).await.unwrap();
        assert_eq!(storage.asked(), (1, 3));
        assert_eq!(corpus.history[0].name, "Two");
        assert_eq!(corpus.counts.embedding_skipped, Some(0));
    }

    #[tokio::test]
    async fn an_outage_is_an_error_and_not_an_old_or_an_empty_corpus() {
        let storage = small_corpus().await;
        let (reader, academic) = (CorpusReader::default(), academic());
        reader.read(&*storage, &academic).await.unwrap();
        half_a_minute_later(&reader).await;

        FaultyStorage::set(&storage.fail_list, true);
        for _ in 0..2 {
            let refused = reader.read(&*storage, &academic).await.err().unwrap();
            assert!(format!("{refused:#}").contains("simulated storage outage"));
        }

        FaultyStorage::set(&storage.fail_list, false);
        let corpus = reader.read(&*storage, &academic).await.unwrap();
        assert_eq!(corpus.counts.catalog_entries, 3);
    }
}
