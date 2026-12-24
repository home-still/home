//! Can the embedder behind myelin be indexed with?
//!
//! myelin makes the vectors of every store: it asks an OpenAI-compatible
//! endpoint for them, `distill_server.embed_url`, with [`EMBED_MODEL`].
//! Distill embeds nothing itself. It proves two things about that endpoint
//! with a request like myelin's own, at startup and before every index, and
//! refuses to serve or index otherwise:
//!
//! * the model reads a long chunk to its end. The answer says how many
//!   tokens were read;
//! * it runs on a GPU. The project rule is that distill embedding runs there
//!   and nowhere else. No endpoint says where its model is, but a GPU reads
//!   the probe in a tenth of a second and a CPU takes two and more.
//!
//! What another program holds says nothing about it. Until 2026-12-24 the
//! server asked ollama where *ollama's* copy of the model was, and every
//! health check that did not find one had it loaded: 0.9 GB of the card, for
//! good, beside the server that really embeds.

use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;

use crate::error::DistillError;

/// The embedding model, by the name myelin asks for it. Fixed: the vectors
/// of one collection must all come from one model.
///
/// It is `bge-m3` with a batch as long as its context, 8,192 tokens. In an
/// ollama it is made with `ollama create` ([`EMBED_MODEL_SETUP`]): a stock
/// `bge-m3` has the same weights and a 2,048-token batch, and it embeds a
/// longer input from its first 2,048 tokens or refuses it. A llama-server
/// needs `-b 8192 -ub 8192`, and refuses a longer input than that.
pub const EMBED_MODEL: &str = "bge-m3-8k:latest";

/// How [`EMBED_MODEL`] is made, for the error an endpoint without it gets.
pub const EMBED_MODEL_SETUP: &str = "in ollama, `ollama pull bge-m3`, then `ollama create \
     bge-m3-8k` from a Modelfile holding `FROM bge-m3` and `PARAMETER num_batch 8192`; with \
     llama-server, `-b 8192 -ub 8192`";

/// Tokens a stock model reads of one input, whatever its context says
/// (measured, ollama 0.40.3).
const STOCK_BATCH_TOKENS: u64 = 2048;

/// The word the long probe repeats: one token for bge-m3's tokenizer.
const PROBE_WORD: &str = "the ";

/// Words in the long probe (measured: they come back as 2,102 tokens). Just
/// over the stock batch, which is the limit the probe exists to catch, and no
/// longer: ollama's runner keeps host memory for the longest input it has
/// read (measured 2026-11-26: 3.4 GiB after 2,102 tokens, 5.4 GiB after
/// 4,502, 9.0 GiB after 8,002).
const LONG_PROBE_WORDS: u64 = 2100;

const _: () = assert!(LONG_PROBE_WORDS > STOCK_BATCH_TOKENS);

/// Longest a GPU takes for the long probe. Measured 2026-12-24 with
/// llama-server: 68 to 126 ms on an RTX 3090 that also serves other models,
/// 2.5 s on the twelve cores of the Ryzen 9 5900X beside it.
const GPU_READS_LONG_PROBE_WITHIN: Duration = Duration::from_secs(1);

/// Longest one request may take before the endpoint counts as down.
const ANSWERS_WITHIN: Duration = Duration::from_secs(30);

/// Device reported when the model reads as fast as a GPU does.
pub const DEVICE_CUDA: &str = "cuda";

/// Device reported when it does not.
pub const DEVICE_CPU: &str = "cpu";

#[derive(Deserialize)]
struct Embeddings {
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: u64,
}

struct Read {
    tokens: u64,
    took: Duration,
}

fn backend(what: &str, e: impl std::fmt::Display) -> DistillError {
    DistillError::Backend(format!("embedder {what}: {e}"))
}

/// The embeddings route below `embed_url`, which must be an http(s) URL with
/// a host and end in `/v1`, as the clients of such an endpoint write it.
pub fn parse_embed_url(embed_url: &str) -> Result<reqwest::Url, DistillError> {
    let refuse =
        |why: String| DistillError::Config(format!("embed_url {embed_url:?} is invalid: {why}"));
    let mut url = reqwest::Url::parse(embed_url).map_err(|e| refuse(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(refuse("it must be an http(s) URL with a host".into()));
    }
    let path = url.path().trim_end_matches('/').to_string();
    if !path.ends_with("/v1") {
        return Err(refuse(
            "it must end in /v1, as in http://localhost:11434/v1".into(),
        ));
    }
    url.set_path(&format!("{path}/embeddings"));
    Ok(url)
}

/// The endpoint myelin asks for its vectors, and where the last proof found
/// its model.
pub struct Embedder {
    http: reqwest::Client,
    endpoint: reqwest::Url,
    gpu_reads_long_probe_within: Duration,
    proven: Mutex<Option<&'static str>>,
}

impl Embedder {
    pub fn new(embed_url: &str) -> Result<Self, DistillError> {
        let http = hs_common::http::client_builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(ANSWERS_WITHIN)
            .build()
            .map_err(|e| DistillError::Config(format!("building the embedder's client: {e}")))?;
        Ok(Self {
            http,
            endpoint: parse_embed_url(embed_url)?,
            gpu_reads_long_probe_within: GPU_READS_LONG_PROBE_WITHIN,
            proven: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_a_gpu_that_reads_within(mut self, limit: Duration) -> Self {
        self.gpu_reads_long_probe_within = limit;
        self
    }

    async fn read(&self, words: u64) -> Result<Read, DistillError> {
        let input = PROBE_WORD.repeat(words as usize);
        let began = Instant::now();
        let response = self
            .http
            .post(self.endpoint.clone())
            .json(&serde_json::json!({"model": EMBED_MODEL, "input": input}))
            .send()
            .await
            .map_err(|e| backend("unreachable", e))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(backend(
                "refused a probe",
                format!("{status}: {}", body.chars().take(200).collect::<String>()),
            ));
        }
        let answer: Embeddings = response
            .json()
            .await
            .map_err(|e| backend("answered with an unreadable body", e))?;
        let took = began.elapsed();
        let usage = answer.usage.ok_or_else(|| {
            backend(
                "answered a probe",
                "it does not say how many tokens were read",
            )
        })?;
        Ok(Read {
            tokens: usage.prompt_tokens,
            took,
        })
    }

    /// Where the model runs, [`DEVICE_CUDA`] or [`DEVICE_CPU`], by one long
    /// probe. An endpoint that reads less than the whole probe is an error:
    /// it would embed every long chunk from its beginning only, and nothing
    /// downstream can tell.
    ///
    /// A slow answer is asked for once more. The first may have found the
    /// model not loaded, or waited behind somebody else's batch.
    pub async fn prove(&self) -> Result<&'static str, DistillError> {
        let mut read = self.read(LONG_PROBE_WORDS).await?;
        if read.took > self.gpu_reads_long_probe_within {
            read = self.read(LONG_PROBE_WORDS).await?;
        }
        if read.tokens < LONG_PROBE_WORDS {
            return Err(DistillError::Backend(format!(
                "the embedder read {} tokens of a {LONG_PROBE_WORDS}-word probe with \
                 {EMBED_MODEL}: its batch is smaller than the model's context, so a long chunk \
                 would be embedded from its beginning only. Make the model again: \
                 {EMBED_MODEL_SETUP}",
                read.tokens
            )));
        }
        let device = if read.took <= self.gpu_reads_long_probe_within {
            DEVICE_CUDA
        } else {
            DEVICE_CPU
        };
        tracing::debug!(
            took_ms = read.took.as_millis() as u64,
            device,
            "embedder probed"
        );
        *self.proven.lock() = Some(device);
        Ok(device)
    }

    /// Where the model runs, for the probes that come several times a
    /// minute: one word shows that the endpoint answers, and the device is
    /// the one last proven. An endpoint that was not on a GPU then, or never
    /// asked, is proven now.
    pub async fn answers(&self) -> Result<&'static str, DistillError> {
        let proven = *self.proven.lock();
        if proven != Some(DEVICE_CUDA) {
            return self.prove().await;
        }
        self.read(1).await?;
        Ok(DEVICE_CUDA)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{fake_embedder, serve, EmbedderMode, FakeEmbedder, Reply};

    fn read_of(tokens: u64) -> String {
        serde_json::json!({"data": [{"embedding": [0.0]}], "usage": {"prompt_tokens": tokens}})
            .to_string()
    }

    fn words_asked(fake: &FakeEmbedder) -> Vec<usize> {
        fake.http
            .recorded()
            .iter()
            .map(|r| r.body.matches(PROBE_WORD).count())
            .collect()
    }

    #[tokio::test]
    async fn a_model_that_reads_the_whole_probe_fast_is_on_the_gpu() {
        let fake = fake_embedder(EmbedderMode::Cuda).await;
        assert_eq!(fake.embedder().prove().await.unwrap(), DEVICE_CUDA);
        let requests = fake.http.recorded();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(requests[0].request_line.starts_with("POST /v1/embeddings"));
        assert!(requests[0].body.contains(EMBED_MODEL));
        assert_eq!(words_asked(&fake), [LONG_PROBE_WORDS as usize]);
    }

    #[tokio::test]
    async fn a_slow_model_is_asked_once_more_and_is_on_the_cpu_when_it_is_slow_again() {
        let fake = fake_embedder(EmbedderMode::Cpu).await;
        assert_eq!(fake.embedder().prove().await.unwrap(), DEVICE_CPU);
        assert_eq!(words_asked(&fake), [LONG_PROBE_WORDS as usize; 2]);
    }

    #[tokio::test]
    async fn a_model_that_was_only_loading_is_on_the_gpu() {
        let fake = fake_embedder(EmbedderMode::Loading).await;
        assert_eq!(fake.embedder().prove().await.unwrap(), DEVICE_CUDA);
        assert_eq!(words_asked(&fake).len(), 2);
    }

    #[tokio::test]
    async fn a_model_that_reads_only_the_stock_batch_is_refused() {
        let fake = serve(|_| Reply::Json(200, read_of(STOCK_BATCH_TOKENS))).await;
        let err = Embedder::new(&format!("{}/v1", fake.url()))
            .unwrap()
            .prove()
            .await
            .unwrap_err();
        let read = format!("read {STOCK_BATCH_TOKENS} tokens");
        assert!(
            matches!(&err, DistillError::Backend(m) if m.contains(&read) && m.contains("num_batch 8192")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn health_asks_for_one_word_once_the_gpu_is_proven() {
        let fake = fake_embedder(EmbedderMode::Cuda).await;
        let embedder = fake.embedder();
        for _ in 0..3 {
            assert_eq!(embedder.answers().await.unwrap(), DEVICE_CUDA);
        }
        assert_eq!(words_asked(&fake), [LONG_PROBE_WORDS as usize, 1, 1]);
    }

    #[tokio::test]
    async fn a_model_found_on_the_cpu_is_proven_again_until_it_is_back() {
        let fake = fake_embedder(EmbedderMode::Cpu).await;
        let embedder = fake.embedder();
        assert_eq!(embedder.answers().await.unwrap(), DEVICE_CPU);
        *fake.mode.lock() = EmbedderMode::Cuda;
        assert_eq!(embedder.answers().await.unwrap(), DEVICE_CUDA);
    }

    #[tokio::test]
    async fn an_answer_that_cannot_be_trusted_is_a_backend_error() {
        for (status, body) in [
            (500, r#"{"error":"boom"}"#),
            (200, "not json"),
            (200, r#"{"data":[{"embedding":[0.0]}]}"#),
        ] {
            let fake = serve(move |_| Reply::Json(status, body.into())).await;
            let err = Embedder::new(&format!("{}/v1", fake.url()))
                .unwrap()
                .prove()
                .await
                .unwrap_err();
            assert!(matches!(err, DistillError::Backend(_)), "{body}: {err}");
        }
    }

    #[test]
    fn the_url_is_the_one_myelin_has() {
        for url in ["http://127.0.0.1:7496/v1", "http://127.0.0.1:7496/v1/"] {
            assert_eq!(
                parse_embed_url(url).unwrap().as_str(),
                "http://127.0.0.1:7496/v1/embeddings"
            );
        }
        for bad in ["not a url", "ftp://host/v1", "http://localhost:11434"] {
            assert!(
                matches!(parse_embed_url(bad), Err(DistillError::Config(_))),
                "{bad}"
            );
        }
    }
}
