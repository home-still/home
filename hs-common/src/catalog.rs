use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CatalogEntry {
    // Paper metadata (from search/download)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<AuthorEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abstract_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cited_by_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub download_urls: Vec<String>,
    /// The address the document was captured from: the page a saved web
    /// document is a copy of. `None` for a document that was not captured
    /// from an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,

    // File references
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_path: Option<String>,

    // Download metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,

    // Conversion metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversion: Option<ConversionMeta>,

    /// Recorded when the source bytes are not a valid PDF (or EPUB / HTML)
    /// at all — e.g. a paywall HTML renamed `.pdf`, truncated downloads,
    /// ransomware stubs. This is not a retry-able error: the *content* is
    /// wrong, so no number of reconvert attempts will succeed. `catalog_
    /// repair`'s `stuck_convert` direction skips rows with this stamp, and
    /// the scribe watch-events daemon writes it before acking NATS so the
    /// queue drains instead of re-processing the same dead files forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion_failed: Option<ConversionFailure>,

    // Embedding metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding: Option<EmbeddingMeta>,

    /// Recorded when the distill indexer chose to skip this document
    /// (empty markdown, zero chunks after quality filtering, etc). Lets
    /// `catalog_list` surface "stuck" documents and lets backfill avoid
    /// retrying known dead-ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_skip: Option<EmbeddingSkip>,

    /// Recorded by the abstracts pipeline when this paper has been
    /// embedded into the `abstracts` store. Distinct
    /// from `embedding` — that one tracks full-body chunks in the
    /// `academic` store. Used by `hs distill abstracts reconcile` to
    /// idempotently re-run only entries that haven't been embedded yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstract_embed: Option<AbstractEmbedStamp>,

    /// Recorded when `catalog_repair` synthesized a row for an orphan file
    /// (PDF/HTML on disk with no prior catalog entry). Distinguishes
    /// repaired rows from rows produced by the normal download path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<RepairMeta>,

    /// Personal-store category, set at ingest by the `personal` crate. Always
    /// `None` for academic papers; `Some` only for documents that came in
    /// through `hs personal add`. Indexed with the document's records, so a
    /// search of the `personal` store can filter by category without a
    /// sidecar walk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,

    /// Original source format (`pdf`, `epub`, `docx`, `md`, `txt`). Set by the
    /// `personal` crate alongside `category`. Lets the catalog distinguish
    /// PDF from non-PDF inputs without having to stat the original file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_format: Option<String>,
}

/// A successful conversion. The presence of this struct on a catalog
/// entry means "markdown exists and is usable" — there is no `failed`
/// state. If a converter errors, the operator sees it in logs and no
/// `conversion` block is written. One path per feature.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversionMeta {
    /// Descriptive name of the converter that produced this markdown:
    /// `"scribe-vlm"`, `"html-parser"`, `"epub-parser"`, or a
    /// `"catalog_repair:<direction>"` marker for synthesized repair rows.
    pub server: String,
    /// Wall-clock convert time. Stored as `f64` so sub-second conversions
    /// (tiny EPUBs / HTMLs) don't read as zero.
    pub duration_secs: f64,
    pub total_pages: u64,
    pub converted_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<PageOffset>,
    /// Which backend in the scribe chain produced this markdown. Distinct
    /// from `server` — `server` is the pipeline class ("scribe-vlm"),
    /// `converted_by` identifies the specific VLM (`"olmocr"`, `"glm_ocr"`).
    /// `None` for legacy rows written before the chain feature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_by: Option<String>,
    /// Ordered log of backends tried before this success. Empty when the
    /// primary backend succeeded on first attempt; populated when the
    /// chain escalated past failed primaries before reaching the backend
    /// recorded in `converted_by`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts_log: Vec<AttemptEntry>,
}

/// Terminal convert failure — written when the source is unconvertable by
/// content, not by transient error. Presence of this stamp means "stop
/// trying; look at the reason and either re-download or quarantine."
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversionFailure {
    /// Short machine-readable reason. Canonical values:
    /// `"unsupported_content_type:html"` (paywall HTML saved as .pdf),
    /// `"unsupported_content_type:binary"` (random bytes, truncated
    /// download, encrypted PDF, etc.), `"quarantine_scan:html"` /
    /// `"quarantine_scan:binary"` (flagged by the offline quarantine
    /// sweeper).
    pub reason: String,
    /// RFC3339 timestamp of when this failure was recorded.
    pub at: String,
    /// Attempt counter. Increments by 1 each time the catalog is stamped
    /// for the same stem — orthogonal to `attempts_log`, which is per-
    /// chain-walk. `attempts` is the rough redelivery count, useful for
    /// "this stem failed N times across the whole cluster lifetime";
    /// `attempts_log` is the audit trail of the most recent chain walk.
    #[serde(default = "default_attempts")]
    pub attempts: u32,
    /// Ordered log of backends tried during the most recent chain walk
    /// before all backends were exhausted. Lets operators see WHICH
    /// backends rejected a doc and with WHAT reasons without grepping
    /// scribe logs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts_log: Vec<AttemptEntry>,
}

/// One step in the scribe chain's attempt log, recorded by the orchestrator
/// after each backend returns. Lives on both `ConversionMeta` (success
/// case — shows the path through escalating backends) and
/// `ConversionFailure` (exhaustion case — shows every backend tried).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptEntry {
    /// Backend identifier from `ScribeConfig.servers[].backend` — e.g.
    /// `"olmocr"`, `"glm_ocr"`. Matches the value written to
    /// `ConversionMeta.converted_by` when this attempt was the one that
    /// succeeded.
    pub backend: String,
    /// Classified outcome. Canonical values: `"success"`, `"escalate"`,
    /// `"permanent"`, `"transient"`. The orchestrator maps each backend's
    /// returned error class to one of these before logging.
    pub outcome: String,
    /// Short machine-readable failure reason when `outcome` is not
    /// `"success"` — e.g. `"vlm_repetition_loop"`, `"pdf_parse_error"`,
    /// `"transport_error"`. `None` when the attempt succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// RFC3339 timestamp of when this attempt completed.
    pub at: String,
}

fn default_attempts() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingSkip {
    /// Short machine-readable token, e.g. "empty_markdown",
    /// "zero_chunks_after_quality_filter".
    pub reason: String,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairMeta {
    pub repaired_at: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingMeta {
    pub server: String,
    pub chunks_indexed: u32,
    pub compute_device: String,
    pub embedded_at: String,
}

/// Stamp recorded when a paper's abstract has been embedded into the
/// `abstracts` store. Distinct from `EmbeddingMeta` —
/// that one tracks the full-body chunks in the `academic` store. The two
/// pipelines run independently and stamp different fields.
///
/// `source` records which input the embed actually used so `abstracts
/// status` can report coverage without re-running the coalesce.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbstractEmbedStamp {
    /// `openalex` | `markdown` | `title_only` — see
    /// `hs_distill::abstracts::AbstractSource`.
    pub source: String,
    /// Length of the abstract text that was actually embedded (excluding
    /// the title prefix). `0` for `title_only`.
    pub abstract_chars: u32,
    pub embedded_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageOffset {
    pub page: usize,
    pub char_start: usize,
    pub char_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorEntry {
    pub name: String,
}

/// Compute page-to-character offsets from the final markdown.
/// Pages are separated by [`crate::markdown::PAGE_SEPARATOR`] in the joined
/// output.
pub fn compute_page_offsets(markdown: &str) -> Vec<PageOffset> {
    let separator = crate::markdown::PAGE_SEPARATOR;
    let mut offsets = Vec::new();
    let mut pos = 0;
    for (i, page) in markdown.split(separator).enumerate() {
        offsets.push(PageOffset {
            page: i + 1,
            char_start: pos,
            char_end: pos + page.len(),
        });
        pos += page.len() + separator.len();
    }
    offsets
}

/// How many pages to record, and whether the markdown's page offsets can be
/// trusted as citation provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageAccounting {
    pub total_pages: u64,
    /// False when the offsets don't describe the source's pages, in which
    /// case they must be dropped rather than used to attribute a page.
    pub offsets_trustworthy: bool,
}

/// Reconcile the two independent page signals a conversion produces.
///
/// - `md_pages`: how many `\n\n---\n\n`-delimited pages the backend emitted
///   (see [`compute_page_offsets`]). Every converter now assembles its
///   output via `join_pages`, olmocr included (it is cut at olmocr's own
///   per-page spans since rc.384); markdown converted by olmocr before that
///   is one flat blob, so this is 1 for a 52 KB, 14-page paper.
/// - `source_pages`: the PDF's own page count, read by pdfium at ingest to
///   size the conversion timeout.
///
/// Markdown structure wins when it exists, because it is self-consistent
/// with the offsets and survives a miscounting source (the retired lopdf
/// counter undercounted a 282-page book as 8; see
/// `timeout_policy.floor_secs`). Otherwise the source count is the only real
/// information available — using `md_pages` there is what made every
/// olmocr conversion report `1pg`.
///
/// Offsets are untrustworthy exactly when the markdown claims one page but
/// the source has several: a lone offset spanning the whole document makes
/// `resolve_page` report page 1 for every chunk of it.
pub fn resolve_page_accounting(md_pages: u64, source_pages: Option<u32>) -> PageAccounting {
    let total_pages = if md_pages > 1 {
        md_pages
    } else {
        source_pages.map_or(md_pages, u64::from)
    };
    PageAccounting {
        total_pages,
        offsets_trustworthy: md_pages > 1 || total_pages <= 1,
    }
}

// ── Storage-backed catalog access ───────────────────────────────────────
//
// The only way to read or write catalog rows: everything goes through the
// `Storage` trait, so callers point at either a local filesystem or an
// Garage/S3 bucket with the same code, and every stamp helper shares one
// read-modify-write kernel (`read_catalog_entry_via`, which refuses to turn
// a corrupt or unreadable row into an empty one). `prefix` is the sub-path
// inside the storage backend where catalog YAMLs live (e.g. "catalog" for a
// local backend rooted at the project dir, or "" for a dedicated `catalog`
// bucket).

/// The storage key of a stem's catalog entry under the catalog `prefix`:
/// `<prefix>/<shard>/<stem>.yaml`. An invalid stem is an error.
#[cfg(feature = "storage")]
pub fn catalog_key(prefix: &str, stem: &str) -> anyhow::Result<String> {
    crate::validate_stem(stem).map_err(|e| anyhow::anyhow!("catalog stem {stem:?}: {e}"))?;
    let key = crate::sharded_key(stem, "yaml");
    Ok(if prefix.is_empty() {
        key
    } else {
        format!("{}/{}", prefix.trim_end_matches('/'), key)
    })
}

/// Read a catalog entry through storage. Distinguishes three states:
/// `Ok(Some(entry))` on a successful read, `Ok(None)` when the object is
/// genuinely absent, `Err(_)` on a transient storage error or a corrupt
/// YAML row. rc.306 P0-10: a corrupt row is not an orphan — earlier code
/// chained `.ok()` on both the storage GET and the YAML parse, collapsing
/// both into "missing", which let catalog_repair misclassify corruption
/// as a deletion candidate.
///
/// The HEAD comes first so that a storage-layer failure is reported as such
/// (it does not depend on how a backend words its GET errors); a row that
/// disappears between the HEAD and the GET is absent, not an error.
#[cfg(feature = "storage")]
pub async fn read_catalog_entry_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
) -> anyhow::Result<Option<CatalogEntry>> {
    let key = catalog_key(prefix, stem)?;
    if storage.head(&key).await?.is_none() {
        return Ok(None);
    }
    let bytes = match storage.get(&key).await {
        Ok(bytes) => bytes,
        Err(e) if crate::storage::is_not_found(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let entry: CatalogEntry = serde_yaml_ng::from_slice(&bytes)
        .map_err(|e| anyhow::anyhow!("catalog YAML parse failed for {key}: {e}"))?;
    Ok(Some(entry))
}

#[cfg(feature = "storage")]
pub async fn write_catalog_entry_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    entry: &CatalogEntry,
) -> anyhow::Result<()> {
    let key = catalog_key(prefix, stem)?;
    let yaml = serde_yaml_ng::to_string(entry)?;
    storage.put(&key, yaml.into_bytes()).await
}

#[cfg(feature = "storage")]
pub async fn delete_catalog_entry_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
) -> anyhow::Result<()> {
    let key = catalog_key(prefix, stem)?;
    storage.delete(&key).await
}

/// The stem of a listed catalog object, or `None` when the object is not a
/// catalog row: anything but a `.yaml` file, and macOS AppleDouble `._*`
/// metadata files. One definition for every lister below.
#[cfg(feature = "storage")]
fn catalog_row_stem(key: &str) -> Option<&str> {
    let filename = key.rsplit('/').next().unwrap_or(key);
    if filename.starts_with("._") {
        return None;
    }
    filename.strip_suffix(".yaml")
}

/// List the stems of every catalog entry under `prefix`.
///
/// Walks `Storage::list(prefix)`, keeps keys ending in `.yaml`, strips the
/// sharded `XX/` directory, and returns the stem (filename without extension).
/// Works identically for `LocalFsStorage` (recursive fs walk) and `S3Storage`.
#[cfg(feature = "storage")]
pub async fn list_catalog_stems_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
) -> anyhow::Result<Vec<String>> {
    let objects = storage.list(prefix).await?;
    Ok(objects
        .iter()
        .filter_map(|obj| catalog_row_stem(&obj.key))
        .map(str::to_string)
        .collect())
}

/// List every catalog entry under `prefix`, deserialized.
///
/// Returns `(stem, ObjectMeta, CatalogEntry)` tuples so callers can preserve
/// filesystem mtime ordering (for history panes) without a second roundtrip.
/// Entries that fail to deserialize are an `Err` naming the key (a skipped row
/// vanishes from every listing); a row deleted between the listing and its GET
/// is skipped; any other GET
/// failure is an `Err`, because a partial list reads as a smaller catalog
/// (rows that "do not exist" get re-embedded, mislabelled, or purged).
#[cfg(feature = "storage")]
pub async fn list_catalog_entries_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
) -> anyhow::Result<Vec<(String, crate::storage::ObjectMeta, CatalogEntry)>> {
    let objects = storage.list(prefix).await?;
    let mut out = Vec::with_capacity(objects.len());
    for obj in objects {
        let Some(stem) = catalog_row_stem(&obj.key).map(str::to_string) else {
            continue;
        };
        let bytes = match storage.get(&obj.key).await {
            Ok(bytes) => bytes,
            Err(e) if crate::storage::is_not_found(&e) => continue,
            Err(e) => return Err(e.context(format!("read catalog entry {}", obj.key))),
        };
        let entry = serde_yaml_ng::from_slice::<CatalogEntry>(&bytes)
            .map_err(|e| anyhow::anyhow!("catalog YAML parse failed for {}: {e}", obj.key))?;
        out.push((stem, obj, entry));
    }
    Ok(out)
}

/// Default concurrency for the parallel catalog fetcher — one HTTP connection
/// per fetch, bounded against local Garage's typical inflight ceiling.
#[cfg(feature = "storage")]
pub const CATALOG_FETCH_CONCURRENCY: usize = 24;

/// Parallel variant of [`list_catalog_entries_via`] used by `catalog_repair`.
///
/// The serial version issues one awaited `storage.get` per YAML — fine for a
/// dozen rows, but at O(N) × single-flight latency it blows through the
/// MCP 4-minute client budget on a few-thousand-row catalog. This fetcher
/// spreads the per-key GETs across `concurrency` in-flight requests via
/// `futures::stream::buffer_unordered`, then re-slots them into their
/// `storage.list` order so callers observe the same sequence the serial
/// version would produce.
///
/// Error policy (divergent from `list_catalog_entries_via` by design):
/// - A row deleted between the listing and its GET (not-found) is skipped.
/// - Any other per-key `storage.get` failure or 10s timeout → `Err` from the
///   whole fetcher, with the offending key in the message: a partial list
///   reads as a smaller catalog.
/// - Deserialization failure of a fetched YAML → `Err` naming the key: a
///   skipped row vanishes from every listing, status and drift count.
///
/// `on_progress(done, total)` fires every 64 completed GETs and once at the
/// end. `total` is the post-filter YAML count (skips `._` hidden files and
/// non-`.yaml` extensions), not the raw list length.
#[cfg(feature = "storage")]
pub async fn list_catalog_entries_parallel(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    concurrency: usize,
    on_progress: impl FnMut(usize, usize),
) -> anyhow::Result<Vec<(String, crate::storage::ObjectMeta, CatalogEntry)>> {
    let rows = catalog_rows_of(storage.list(prefix).await?);
    fetch_catalog_rows(storage, rows, concurrency, |entry| entry, on_progress).await
}

/// The catalog rows among the listed `objects`, each with its stem.
#[cfg(feature = "storage")]
fn catalog_rows_of(
    objects: Vec<crate::storage::ObjectMeta>,
) -> Vec<(String, crate::storage::ObjectMeta)> {
    objects
        .into_iter()
        .filter_map(|obj| Some((catalog_row_stem(&obj.key)?.to_string(), obj)))
        .collect()
}

/// Read `rows`, `concurrency` at a time, and give what `keep` makes of each, in their order.
/// The error policy is that of [`list_catalog_entries_parallel`].
#[cfg(feature = "storage")]
async fn fetch_catalog_rows<T>(
    storage: &dyn crate::storage::Storage,
    rows: Vec<(String, crate::storage::ObjectMeta)>,
    concurrency: usize,
    keep: impl Fn(CatalogEntry) -> T,
    mut on_progress: impl FnMut(usize, usize),
) -> anyhow::Result<Vec<(String, crate::storage::ObjectMeta, T)>> {
    use futures::stream::{self, StreamExt};
    use std::time::Duration;

    let total = rows.len();
    let mut slotted: Vec<Option<(String, crate::storage::ObjectMeta, T)>> =
        (0..total).map(|_| None).collect();
    let mut done: usize = 0;

    let mut stream = stream::iter(rows.into_iter().enumerate().map(|(slot, (stem, obj))| {
        let key = obj.key.clone();
        async move {
            let res = tokio::time::timeout(Duration::from_secs(10), storage.get(&key)).await;
            (slot, obj, stem, key, res)
        }
    }))
    .buffer_unordered(concurrency.max(1));

    while let Some((slot, obj, stem, key, res)) = stream.next().await {
        let bytes = match res {
            Ok(Ok(b)) => Some(b),
            // Listed, then deleted before its GET: the row is gone, not
            // broken (same rule as `list_catalog_entries_via`).
            Ok(Err(e)) if crate::storage::is_not_found(&e) => None,
            Ok(Err(e)) => {
                return Err(anyhow::anyhow!(
                    "list_catalog_entries_parallel: storage.get({key}) failed: {e}"
                ));
            }
            Err(_elapsed) => {
                return Err(anyhow::anyhow!(
                    "list_catalog_entries_parallel: storage.get({key}) timed out after 10s"
                ));
            }
        };
        done += 1;
        if done.is_multiple_of(64) || done == total {
            on_progress(done, total);
        }
        let Some(bytes) = bytes else {
            continue;
        };
        let entry = serde_yaml_ng::from_slice::<CatalogEntry>(&bytes)
            .map_err(|e| anyhow::anyhow!("catalog YAML parse failed for {key}: {e}"))?;
        slotted[slot] = Some((stem, obj, keep(entry)));
    }

    Ok(slotted.into_iter().flatten().collect())
}

/// The catalog as it was last read, for a reader that comes again and again: another reading lists
/// the rows and fetches those that are new or changed. `T` is what it keeps of a row.
#[cfg(feature = "storage")]
pub struct CatalogRows<T> {
    by_key: std::collections::BTreeMap<String, CatalogRow<T>>,
}

#[cfg(feature = "storage")]
struct CatalogRow<T> {
    stem: String,
    listed_as: crate::storage::ObjectMeta,
    kept: T,
}

#[cfg(feature = "storage")]
impl<T> Default for CatalogRows<T> {
    fn default() -> Self {
        Self {
            by_key: Default::default(),
        }
    }
}

#[cfg(feature = "storage")]
impl<T> CatalogRows<T> {
    /// Bring the rows up to what stands under `prefix`; what was read stays read when it fails.
    pub async fn read_again(
        &mut self,
        storage: &dyn crate::storage::Storage,
        prefix: &str,
        keep: impl Fn(CatalogEntry) -> T,
    ) -> anyhow::Result<()> {
        let listed = catalog_rows_of(storage.list(prefix).await?);
        let standing: std::collections::HashMap<&str, &crate::storage::ObjectMeta> = listed
            .iter()
            .map(|(_, meta)| (meta.key.as_str(), meta))
            .collect();
        self.by_key
            .retain(|key, row| standing.get(key.as_str()) == Some(&&row.listed_as));
        let changed: Vec<_> = listed
            .into_iter()
            .filter(|(_, meta)| !self.by_key.contains_key(&meta.key))
            .collect();
        let fetched =
            fetch_catalog_rows(storage, changed, CATALOG_FETCH_CONCURRENCY, keep, |_, _| {})
                .await?;
        for (stem, listed_as, kept) in fetched {
            let key = listed_as.key.clone();
            let row = CatalogRow {
                stem,
                listed_as,
                kept,
            };
            self.by_key.insert(key, row);
        }
        Ok(())
    }

    /// Each row's stem and what was kept of it, in the order of the keys.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &T)> {
        self.by_key
            .values()
            .map(|row| (row.stem.as_str(), &row.kept))
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }
}

#[cfg(feature = "storage")]
#[allow(clippy::too_many_arguments)]
pub async fn update_conversion_catalog_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    server: &str,
    duration_secs: f64,
    total_pages: u64,
    pages: Vec<PageOffset>,
    markdown_path: &str,
    converted_by: Option<String>,
    attempts_log: Vec<AttemptEntry>,
) -> anyhow::Result<()> {
    let mut entry = read_catalog_entry_via(storage, prefix, stem)
        .await?
        .unwrap_or_default();

    entry.markdown_path = Some(markdown_path.to_string());
    entry.conversion = Some(ConversionMeta {
        server: server.to_string(),
        duration_secs,
        total_pages,
        converted_at: chrono::Utc::now().to_rfc3339(),
        pages,
        converted_by,
        attempts_log,
    });
    // A success supersedes any failure stamped by an earlier backend in
    // the chain (e.g. glm_ocr's QC reject before olmocr converted the
    // same document). Leaving both stamps makes every corrupted/failed
    // reader (`conversion_failed.is_some()`) mislabel a converted paper
    // as dead. The full attempt history survives in
    // `conversion.attempts_log`.
    entry.conversion_failed = None;

    write_catalog_entry_via(storage, prefix, stem, &entry).await
}

/// Stamp a terminal convert failure on the catalog row. Called by the
/// scribe watch-events daemon when the `/convert` endpoint rejects the
/// source bytes as unconvertable (e.g. HTML masquerading as PDF), and by
/// the `hs migrate quarantine-bad-content` sweeper when it relocates a
/// bad file. Idempotent: overwrites any prior stamp (the `attempts`
/// counter is preserved across stamps for future retry policies).
#[cfg(feature = "storage")]
pub async fn update_conversion_failed_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    reason: &str,
    attempts_log: Vec<AttemptEntry>,
) -> anyhow::Result<()> {
    let mut entry = read_catalog_entry_via(storage, prefix, stem)
        .await?
        .unwrap_or_default();
    let attempts = entry
        .conversion_failed
        .as_ref()
        .map(|f| f.attempts.saturating_add(1))
        .unwrap_or(1);
    entry.conversion_failed = Some(ConversionFailure {
        reason: reason.to_string(),
        at: chrono::Utc::now().to_rfc3339(),
        attempts,
        attempts_log,
    });
    write_catalog_entry_via(storage, prefix, stem, &entry).await
}

/// Record the outcome of an indexing attempt: stamp `embedding` when
/// the store got records, otherwise stamp `embedding_skip`. Use this at the
/// integration seam (MCP, event_watch) so a 0-chunks return value is
/// always visible in the catalog rather than indistinguishable from
/// "never tried."
#[cfg(feature = "storage")]
pub async fn record_embedding_outcome_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    server: &str,
    chunks_indexed: u32,
    compute_device: &str,
) -> anyhow::Result<()> {
    if chunks_indexed > 0 {
        update_embedding_catalog_via(
            storage,
            prefix,
            stem,
            server,
            chunks_indexed,
            compute_device,
        )
        .await
    } else {
        update_embedding_skip_via(storage, prefix, stem, "zero_chunks_or_empty").await
    }
}

/// Stamp a skip on the embedding stage. Used by the distill pipeline when
/// it intentionally chooses not to index a document (empty markdown, zero
/// chunks after quality filtering). Without this, the absence of an
/// `embedding` block is indistinguishable from "never tried" and the doc
/// would be retried forever.
#[cfg(feature = "storage")]
pub async fn update_embedding_skip_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    reason: &str,
) -> anyhow::Result<()> {
    let mut entry = read_catalog_entry_via(storage, prefix, stem)
        .await?
        .unwrap_or_default();
    entry.embedding_skip = Some(EmbeddingSkip {
        reason: reason.to_string(),
        at: chrono::Utc::now().to_rfc3339(),
    });
    write_catalog_entry_via(storage, prefix, stem, &entry).await
}

#[cfg(feature = "storage")]
pub async fn update_embedding_catalog_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    server: &str,
    chunks_indexed: u32,
    compute_device: &str,
) -> anyhow::Result<()> {
    if chunks_indexed == 0 {
        return Ok(());
    }
    let mut entry = read_catalog_entry_via(storage, prefix, stem)
        .await?
        .unwrap_or_default();

    entry.embedding = Some(EmbeddingMeta {
        server: server.to_string(),
        chunks_indexed,
        compute_device: compute_device.to_string(),
        embedded_at: chrono::Utc::now().to_rfc3339(),
    });

    write_catalog_entry_via(storage, prefix, stem, &entry).await
}

/// Stamp the `abstracts` embed result onto a catalog entry. Called
/// by `hs distill abstracts build` after the record is written to the store.
/// `source` is `"openalex"`, `"markdown"`, or `"title_only"` — matches the
/// `AbstractSource` enum's serialized form in hs-distill.
#[cfg(feature = "storage")]
pub async fn update_abstract_embed_catalog_via(
    storage: &dyn crate::storage::Storage,
    prefix: &str,
    stem: &str,
    source: &str,
    abstract_chars: u32,
) -> anyhow::Result<()> {
    let mut entry = read_catalog_entry_via(storage, prefix, stem)
        .await?
        .unwrap_or_default();

    entry.abstract_embed = Some(AbstractEmbedStamp {
        source: source.to_string(),
        abstract_chars,
        embedded_at: chrono::Utc::now().to_rfc3339(),
    });

    write_catalog_entry_via(storage, prefix, stem, &entry).await
}

#[cfg(all(test, feature = "storage"))]
mod storage_tests {
    use super::*;
    use crate::storage::{LocalFsStorage, Storage};

    #[tokio::test]
    async fn roundtrip_via_local_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());

        let entry = CatalogEntry {
            title: Some("Example".into()),
            sha256: Some("deadbeef".into()),
            ..Default::default()
        };

        write_catalog_entry_via(&storage, "catalog", "ab123", &entry)
            .await
            .unwrap();

        let got = read_catalog_entry_via(&storage, "catalog", "ab123")
            .await
            .expect("read succeeds")
            .expect("entry present");
        assert_eq!(got.title.as_deref(), Some("Example"));
        assert_eq!(got.sha256.as_deref(), Some("deadbeef"));

        // Empty prefix should also work (bucket-root layout)
        write_catalog_entry_via(&storage, "", "ab123", &entry)
            .await
            .unwrap();
        assert!(read_catalog_entry_via(&storage, "", "ab123")
            .await
            .expect("read succeeds")
            .is_some());
    }

    #[tokio::test]
    async fn duration_secs_subsecond_roundtrip() {
        // A stub PDF that fails in 420 ms must round-trip through YAML as
        // exact f64, not truncate to 0.
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());

        let entry = CatalogEntry {
            conversion: Some(ConversionMeta {
                server: "scribe-vlm".into(),
                duration_secs: 0.42,
                total_pages: 1,
                converted_at: "2026-04-15T19:50:02Z".into(),
                pages: vec![],
                converted_by: None,
                attempts_log: vec![],
            }),
            ..Default::default()
        };
        write_catalog_entry_via(&storage, "catalog", "stub", &entry)
            .await
            .unwrap();

        let got = read_catalog_entry_via(&storage, "catalog", "stub")
            .await
            .expect("read succeeds")
            .expect("entry present");
        let conv = got.conversion.unwrap();
        assert_eq!(conv.duration_secs, 0.42);
    }

    #[test]
    fn duration_secs_back_compat_integer_yaml() {
        // Pre-rc.246 catalog rows wrote duration_secs as an integer. YAML 1.2
        // scalar conversion should let those rows continue to deserialize into
        // the new f64 field — verify so the migration doesn't strand history.
        let yaml = r#"
conversion:
  server: scribe
  duration_secs: 5
  total_pages: 12
  converted_at: "2025-01-01T00:00:00Z"
"#;
        let entry: CatalogEntry =
            serde_yaml_ng::from_str(yaml).expect("integer duration_secs must still parse");
        let conv = entry.conversion.expect("conversion present");
        assert_eq!(conv.duration_secs, 5.0);
        assert_eq!(conv.total_pages, 12);
    }

    #[tokio::test]
    async fn conversion_failed_roundtrip_and_increments_attempts() {
        // Stamp, read back, stamp again — attempts counter should
        // increment so a future retry policy can see how many tries the
        // file has already eaten.
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());

        update_conversion_failed_via(
            &storage,
            "catalog",
            "paywalled",
            "unsupported_content_type:html",
            Vec::new(),
        )
        .await
        .unwrap();
        let entry = read_catalog_entry_via(&storage, "catalog", "paywalled")
            .await
            .expect("read succeeds")
            .expect("row stamped");
        let f1 = entry.conversion_failed.expect("field present");
        assert_eq!(f1.reason, "unsupported_content_type:html");
        assert_eq!(f1.attempts, 1);

        update_conversion_failed_via(
            &storage,
            "catalog",
            "paywalled",
            "unsupported_content_type:html",
            Vec::new(),
        )
        .await
        .unwrap();
        let entry2 = read_catalog_entry_via(&storage, "catalog", "paywalled")
            .await
            .expect("read succeeds")
            .expect("row still present");
        assert_eq!(entry2.conversion_failed.unwrap().attempts, 2);
    }

    #[tokio::test]
    async fn success_clears_prior_conversion_failed_stamp() {
        // Chain escalation: backend 1 stamps conversion_failed (QC
        // reject), backend 2 succeeds. The success stamp must clear the
        // failure or every corrupted-reader mislabels the converted row.
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());

        update_conversion_failed_via(
            &storage,
            "catalog",
            "escalated",
            "vlm_repetition_loop",
            Vec::new(),
        )
        .await
        .unwrap();

        update_conversion_catalog_via(
            &storage,
            "catalog",
            "escalated",
            "scribe-olmocr",
            12.5,
            10,
            vec![],
            "markdown/es/escalated.md",
            Some("olmocr".to_string()),
            vec![],
        )
        .await
        .unwrap();

        let entry = read_catalog_entry_via(&storage, "catalog", "escalated")
            .await
            .expect("read succeeds")
            .expect("row present");
        assert!(entry.conversion.is_some(), "success stamp present");
        assert!(
            entry.conversion_failed.is_none(),
            "stale failure stamp must be cleared by the success write"
        );
    }

    #[tokio::test]
    async fn parallel_fetcher_matches_serial() {
        // 100 valid catalog rows: both fetchers must return the same
        // (stem -> title) set.
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());

        for i in 0..100 {
            let stem = format!("doc_{i:03}");
            let entry = CatalogEntry {
                title: Some(format!("Title {i}")),
                ..Default::default()
            };
            write_catalog_entry_via(&storage, "catalog", &stem, &entry)
                .await
                .unwrap();
        }

        let serial = list_catalog_entries_via(&storage, "catalog").await.unwrap();
        let parallel = list_catalog_entries_parallel(&storage, "catalog", 8, |_, _| {})
            .await
            .unwrap();

        use std::collections::BTreeMap;
        let serial_map: BTreeMap<String, Option<String>> = serial
            .into_iter()
            .map(|(stem, _meta, entry)| (stem, entry.title))
            .collect();
        let parallel_map: BTreeMap<String, Option<String>> = parallel
            .into_iter()
            .map(|(stem, _meta, entry)| (stem, entry.title))
            .collect();

        assert_eq!(serial_map.len(), 100);

        // A malformed row is an error from both fetchers, naming its key,
        // never a silently shorter listing.
        let key = format!("catalog/{}", crate::sharded_key("bad_a", "yaml"));
        storage
            .put(&key, b"{{ not: valid ::: yaml }}\n".to_vec())
            .await
            .unwrap();
        let e1 = list_catalog_entries_via(&storage, "catalog")
            .await
            .unwrap_err();
        let e2 = list_catalog_entries_parallel(&storage, "catalog", 8, |_, _| {})
            .await
            .unwrap_err();
        for e in [e1, e2] {
            assert!(format!("{e:#}").contains("bad_a.yaml"), "{e:#}");
        }
        assert_eq!(parallel_map, serial_map);
    }

    #[tokio::test]
    async fn parallel_fetcher_fails_loud_on_get_error() {
        // A storage where one key's `get` returns `Err` must cause the
        // whole fetcher to fail — not skip the row silently — and the
        // offending key has to appear in the error so operators can
        // diagnose. Same match arm handles the 10s timeout branch; an
        // error-based mock keeps the test synchronous and deterministic.
        use crate::storage::{ObjectMeta, Storage};
        use async_trait::async_trait;
        use std::sync::Arc;

        struct FailOnKey {
            keys: Vec<String>,
            fail: String,
        }

        #[async_trait]
        impl Storage for FailOnKey {
            async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>> {
                if key == self.fail {
                    return Err(anyhow::anyhow!("simulated backend 500"));
                }
                let title = key.trim_end_matches(".yaml").rsplit('/').next().unwrap();
                let entry = CatalogEntry {
                    title: Some(title.into()),
                    ..Default::default()
                };
                Ok(serde_yaml_ng::to_string(&entry)?.into_bytes())
            }
            async fn put(&self, _: &str, _: Vec<u8>) -> anyhow::Result<()> {
                unimplemented!()
            }
            async fn head(&self, _: &str) -> anyhow::Result<Option<ObjectMeta>> {
                unimplemented!()
            }
            async fn list(&self, _: &str) -> anyhow::Result<Vec<ObjectMeta>> {
                Ok(self
                    .keys
                    .iter()
                    .map(|k| ObjectMeta {
                        key: k.clone(),
                        size: 1,
                        last_modified: None,
                        etag: None,
                    })
                    .collect())
            }
            async fn delete(&self, _: &str) -> anyhow::Result<()> {
                unimplemented!()
            }
        }

        let keys: Vec<String> = (0..5).map(|i| format!("catalog/xx/doc_{i}.yaml")).collect();
        let fail = keys[2].clone();
        let storage = Arc::new(FailOnKey {
            keys,
            fail: fail.clone(),
        });

        let err = list_catalog_entries_parallel(&*storage, "catalog", 4, |_, _| {})
            .await
            .expect_err("must fail loud on GET error");
        let msg = err.to_string();
        assert!(
            msg.contains(&fail) && msg.contains("failed"),
            "error must name the offending key: {msg}"
        );
    }

    #[tokio::test]
    async fn parallel_fetcher_skips_a_row_deleted_mid_listing() {
        use crate::storage::ObjectMeta;
        use async_trait::async_trait;

        struct Vanishing {
            keys: Vec<String>,
            gone: String,
            broken: Option<String>,
        }

        #[async_trait]
        impl Storage for Vanishing {
            async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>> {
                if key == self.gone {
                    return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
                }
                if self.broken.as_deref() == Some(key) {
                    return Err(anyhow::anyhow!("simulated backend 500"));
                }
                Ok(serde_yaml_ng::to_string(&CatalogEntry::default())?.into_bytes())
            }
            async fn put(&self, _: &str, _: Vec<u8>) -> anyhow::Result<()> {
                unimplemented!()
            }
            async fn head(&self, _: &str) -> anyhow::Result<Option<ObjectMeta>> {
                unimplemented!()
            }
            async fn list(&self, _: &str) -> anyhow::Result<Vec<ObjectMeta>> {
                Ok(self
                    .keys
                    .iter()
                    .map(|k| ObjectMeta {
                        key: k.clone(),
                        size: 1,
                        last_modified: None,
                        etag: None,
                    })
                    .collect())
            }
            async fn delete(&self, _: &str) -> anyhow::Result<()> {
                unimplemented!()
            }
        }

        let keys: Vec<String> = (0..4).map(|i| format!("catalog/xx/doc_{i}.yaml")).collect();
        let ok = Vanishing {
            keys: keys.clone(),
            gone: keys[1].clone(),
            broken: None,
        };
        let rows = list_catalog_entries_parallel(&ok, "catalog", 4, |_, _| {})
            .await
            .unwrap();
        let stems: Vec<&str> = rows.iter().map(|(s, _, _)| s.as_str()).collect();
        assert_eq!(stems, ["doc_0", "doc_2", "doc_3"]);

        let bad = Vanishing {
            keys: keys.clone(),
            gone: keys[1].clone(),
            broken: Some(keys[2].clone()),
        };
        let err = list_catalog_entries_parallel(&bad, "catalog", 4, |_, _| {})
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&keys[2]), "{err}");
    }

    // ── P0-10 regression: three-state read ────────────────────────────

    #[tokio::test]
    async fn read_missing_entry_returns_ok_none() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());
        let out = read_catalog_entry_via(&storage, "catalog", "no-such-stem")
            .await
            .expect("missing object → Ok(None), not Err");
        assert!(out.is_none(), "missing object should be Ok(None)");
    }

    #[tokio::test]
    async fn read_corrupt_entry_returns_err_not_none() {
        // A corrupt row is NOT an orphan — earlier code returned None on a
        // parse failure, which let catalog_repair misclassify it as
        // "catalog vanished" and synthesize a replacement row, masking the
        // underlying corruption. P0-10 requires a distinct Err path.
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());
        let key = format!("catalog/{}", crate::sharded_key("corrupt", "yaml"));
        storage
            .put(&key, b"{{ not valid yaml ::: at all }}\n".to_vec())
            .await
            .unwrap();
        let err = read_catalog_entry_via(&storage, "catalog", "corrupt")
            .await
            .expect_err("corrupt YAML must surface as Err");
        let msg = err.to_string();
        assert!(
            msg.contains("YAML parse") || msg.contains("parse"),
            "error should mention YAML parse failure: {msg}"
        );
    }

    #[tokio::test]
    async fn write_catalog_entry_surfaces_io_errors() {
        // Pointing the storage root at a regular file forces `create_dir_all`
        // to error — exactly the class of failure that the pre-P0-9
        // `let _ = ...` shrugged off. We need the error to propagate.
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("not-a-dir");
        std::fs::write(&sentinel, b"blocking file\n").unwrap();
        let storage = LocalFsStorage::new(&sentinel);
        let entry = CatalogEntry {
            title: Some("doomed".into()),
            ..Default::default()
        };
        let res = write_catalog_entry_via(&storage, "", "abcdef", &entry).await;
        assert!(
            res.is_err(),
            "write into a path blocked by a regular file must error"
        );
    }

    /// RA-29: every stamp helper reads through `read_catalog_entry_via`, so a
    /// corrupt row is an error — never a fresh near-empty row written over
    /// the top of it.
    #[tokio::test]
    async fn stamping_a_corrupt_row_errors_and_leaves_it_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());
        let key = format!("catalog/{}", crate::sharded_key("corrupt", "yaml"));
        let garbage = b"{{ not valid yaml ::: at all }}\n".to_vec();
        storage.put(&key, garbage.clone()).await.unwrap();

        update_embedding_skip_via(&storage, "catalog", "corrupt", "why")
            .await
            .unwrap_err();
        update_embedding_catalog_via(&storage, "catalog", "corrupt", "srv", 3, "cuda")
            .await
            .unwrap_err();
        update_abstract_embed_catalog_via(&storage, "catalog", "corrupt", "openalex", 10)
            .await
            .unwrap_err();
        update_conversion_failed_via(&storage, "catalog", "corrupt", "bad", Vec::new())
            .await
            .unwrap_err();
        update_conversion_catalog_via(
            &storage,
            "catalog",
            "corrupt",
            "srv",
            1.0,
            1,
            Vec::new(),
            "markdown/co/corrupt.md",
            None,
            Vec::new(),
        )
        .await
        .unwrap_err();

        assert_eq!(storage.get(&key).await.unwrap(), garbage);
    }

    /// A stem that is not a single file-name component never reaches storage.
    #[tokio::test]
    async fn catalog_rejects_stems_that_escape_the_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = LocalFsStorage::new(tmp.path());
        for stem in ["", ".", "..", "a/b", "../x", "a\\b"] {
            read_catalog_entry_via(&storage, "catalog", stem)
                .await
                .expect_err(stem);
            write_catalog_entry_via(&storage, "catalog", stem, &CatalogEntry::default())
                .await
                .expect_err(stem);
            delete_catalog_entry_via(&storage, "catalog", stem)
                .await
                .expect_err(stem);
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn read_storage_error_returns_err() {
        // Storage-layer failures (transient S3, permission, etc.) must
        // NOT collapse to None — orphan-detection logic can't distinguish
        // "gone" from "can't reach the backend right now" otherwise.
        use crate::storage::{ObjectMeta, Storage};
        use async_trait::async_trait;

        struct BrokenStorage;

        #[async_trait]
        impl Storage for BrokenStorage {
            async fn get(&self, _key: &str) -> anyhow::Result<Vec<u8>> {
                Err(anyhow::anyhow!("simulated transient backend failure"))
            }
            async fn put(&self, _: &str, _: Vec<u8>) -> anyhow::Result<()> {
                unimplemented!()
            }
            async fn head(&self, _key: &str) -> anyhow::Result<Option<ObjectMeta>> {
                Err(anyhow::anyhow!("simulated transient backend failure"))
            }
            async fn list(&self, _: &str) -> anyhow::Result<Vec<ObjectMeta>> {
                Ok(Vec::new())
            }
            async fn delete(&self, _: &str) -> anyhow::Result<()> {
                unimplemented!()
            }
        }

        let err = read_catalog_entry_via(&BrokenStorage, "catalog", "whatever")
            .await
            .expect_err("storage error must propagate, not collapse to Ok(None)");
        assert!(
            err.to_string().contains("transient backend failure"),
            "storage error should bubble up verbatim: {err}"
        );
    }

    #[tokio::test]
    async fn a_row_deleted_between_head_and_get_reads_as_absent() {
        use crate::storage::{ObjectMeta, Storage};
        use async_trait::async_trait;

        /// HEAD sees the row; by the time of the GET it has been deleted.
        struct DeletedUnderneath;

        #[async_trait]
        impl Storage for DeletedUnderneath {
            async fn get(&self, _: &str) -> anyhow::Result<Vec<u8>> {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound).into())
            }
            async fn put(&self, _: &str, _: Vec<u8>) -> anyhow::Result<()> {
                unimplemented!()
            }
            async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
                Ok(Some(ObjectMeta {
                    key: key.to_string(),
                    size: 1,
                    last_modified: None,
                    etag: None,
                }))
            }
            async fn list(&self, _: &str) -> anyhow::Result<Vec<ObjectMeta>> {
                Ok(Vec::new())
            }
            async fn delete(&self, _: &str) -> anyhow::Result<()> {
                unimplemented!()
            }
        }

        let got = read_catalog_entry_via(&DeletedUnderneath, "catalog", "whatever")
            .await
            .expect("a deleted row is absent, not an error");
        assert!(got.is_none());
    }
}

#[cfg(test)]
mod page_accounting_tests {
    use super::*;

    #[test]
    fn olmocr_flat_blob_reports_the_source_page_count() {
        // The rc.350 bug: olmocr returns one blob with no `\n\n---\n\n`
        // separators, so a 14-page paper recorded `total_pages: 1`. The source
        // already knew the real count.
        let a = resolve_page_accounting(1, Some(14));
        assert_eq!(a.total_pages, 14);
        // A single offset spanning 14 pages would attribute every chunk to
        // page 1, so it must not be kept.
        assert!(!a.offsets_trustworthy);
    }

    #[test]
    fn structured_markdown_wins_over_a_miscounting_source() {
        // The retired lopdf counter undercounted (a 282-page book reported as 8, per
        // `timeout_policy.floor_secs`). When the backend emitted real page
        // structure, that structure is authoritative and its offsets stay.
        let a = resolve_page_accounting(282, Some(8));
        assert_eq!(a.total_pages, 282);
        assert!(a.offsets_trustworthy);
    }

    #[test]
    fn html_and_epub_have_no_source_page_count() {
        // Non-PDF sources carry `pdf_pages: None`; one page is the truth,
        // and its offset legitimately covers the whole document.
        let a = resolve_page_accounting(1, None);
        assert_eq!(a.total_pages, 1);
        assert!(a.offsets_trustworthy);
    }

    #[test]
    fn genuine_single_page_pdf_keeps_its_offset() {
        let a = resolve_page_accounting(1, Some(1));
        assert_eq!(a.total_pages, 1);
        assert!(a.offsets_trustworthy);
    }

    #[test]
    fn page_offsets_track_separators() {
        // Guards the `md_pages` input: two separators means three pages.
        let md = "one\n\n---\n\ntwo\n\n---\n\nthree";
        let offsets = compute_page_offsets(md);
        assert_eq!(offsets.len(), 3);
        assert_eq!(
            resolve_page_accounting(offsets.len() as u64, Some(3)).total_pages,
            3
        );
    }
}

#[cfg(all(test, feature = "storage"))]
mod list_get_failure_tests {
    use super::*;
    use crate::storage::{LocalFsStorage, ObjectMeta, Storage};

    /// Lists what the inner storage has but fails every GET with a
    /// transport-style error (not "not found").
    struct FlakyGet(LocalFsStorage);

    #[async_trait::async_trait]
    impl Storage for FlakyGet {
        async fn get(&self, _: &str) -> anyhow::Result<Vec<u8>> {
            anyhow::bail!("connection reset")
        }
        async fn put(&self, key: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
            self.0.put(key, bytes).await
        }
        async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
            self.0.head(key).await
        }
        async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectMeta>> {
            self.0.list(prefix).await
        }
        async fn delete(&self, key: &str) -> anyhow::Result<()> {
            self.0.delete(key).await
        }
    }

    /// A transient GET failure must not make a catalog row vanish from the
    /// listing: callers treat absence as "no such row".
    #[tokio::test]
    async fn a_failed_get_is_an_error_not_a_missing_row() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FlakyGet(LocalFsStorage::new(tmp.path()));
        write_catalog_entry_via(&storage, "catalog", "ab123", &CatalogEntry::default())
            .await
            .unwrap();

        let err = list_catalog_entries_via(&storage, "catalog")
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("connection reset"), "{err:#}");
    }
}

/// `CatalogRows` reads a row once and then only when it has changed.
#[cfg(all(test, feature = "storage"))]
mod catalog_rows_tests {
    use super::*;
    use crate::storage::{LocalFsStorage, ObjectMeta, Storage};
    use std::sync::Mutex;

    /// A store that notes each row it is asked for, and refuses the one named `broken`.
    struct Asked {
        inner: LocalFsStorage,
        _dir: tempfile::TempDir,
        rows: Mutex<Vec<String>>,
        broken: Mutex<Option<String>>,
    }

    impl Asked {
        async fn with(stems: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Self {
                inner: LocalFsStorage::new(dir.path()),
                _dir: dir,
                rows: Mutex::default(),
                broken: Mutex::default(),
            };
            for stem in stems {
                store.holds(stem, stem).await;
            }
            store
        }

        async fn holds(&self, stem: &str, title: &str) {
            let entry = CatalogEntry {
                title: Some(title.into()),
                ..Default::default()
            };
            let yaml = serde_yaml_ng::to_string(&entry).unwrap();
            self.inner
                .put(&format!("catalog/{stem}.yaml"), yaml.into_bytes())
                .await
                .unwrap();
        }

        fn taken(&self) -> Vec<String> {
            let mut rows = std::mem::take(&mut *self.rows.lock().unwrap());
            rows.sort();
            rows
        }
    }

    #[async_trait::async_trait]
    impl Storage for Asked {
        async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>> {
            self.rows.lock().unwrap().push(key.to_string());
            if self.broken.lock().unwrap().as_deref() == Some(key) {
                anyhow::bail!("simulated storage outage");
            }
            self.inner.get(key).await
        }
        async fn put(&self, key: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
            self.inner.put(key, bytes).await
        }
        async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
            self.inner.head(key).await
        }
        async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ObjectMeta>> {
            self.inner.list(prefix).await
        }
        async fn delete(&self, key: &str) -> anyhow::Result<()> {
            self.inner.delete(key).await
        }
    }

    fn titles(rows: &CatalogRows<Option<String>>) -> Vec<(String, String)> {
        rows.iter()
            .map(|(stem, title)| (stem.to_string(), title.clone().unwrap()))
            .collect()
    }

    fn named(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(stem, title)| (stem.to_string(), title.to_string()))
            .collect()
    }

    #[tokio::test]
    async fn another_reading_fetches_the_rows_that_changed_and_forgets_those_that_are_gone() {
        let store = Asked::with(&["a", "b", "c"]).await;
        let mut rows = CatalogRows::default();
        rows.read_again(&store, "catalog", |row| row.title)
            .await
            .unwrap();
        assert_eq!(store.taken().len(), 3);

        store.holds("b", "a longer title than before").await;
        store.holds("d", "d").await;
        store.delete("catalog/c.yaml").await.unwrap();
        rows.read_again(&store, "catalog", |row| row.title)
            .await
            .unwrap();

        assert_eq!(store.taken(), ["catalog/b.yaml", "catalog/d.yaml"]);
        assert_eq!(
            titles(&rows),
            named(&[("a", "a"), ("b", "a longer title than before"), ("d", "d")])
        );
    }

    #[tokio::test]
    async fn a_reading_that_fails_is_an_error_and_the_next_one_fetches_what_was_missing() {
        let store = Asked::with(&["a", "b"]).await;
        let mut rows = CatalogRows::default();
        rows.read_again(&store, "catalog", |row| row.title)
            .await
            .unwrap();
        store.taken();

        store.holds("c", "c").await;
        *store.broken.lock().unwrap() = Some("catalog/c.yaml".into());
        let refused = rows
            .read_again(&store, "catalog", |row| row.title)
            .await
            .unwrap_err();
        assert!(format!("{refused:#}").contains("catalog/c.yaml"));

        *store.broken.lock().unwrap() = None;
        store.taken();
        rows.read_again(&store, "catalog", |row| row.title)
            .await
            .unwrap();
        assert_eq!(store.taken(), ["catalog/c.yaml"]);
        assert_eq!(rows.len(), 3);
    }
}
