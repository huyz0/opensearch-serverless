//! Registering a local model by `url`: the request answers at once with a task, and a
//! thread of that task downloads the file into chunk blobs, checks its SHA-256 and then
//! writes the model, so a model that is not whole is never visible. At most 32 tasks run
//! on a node (ADR 0072); a failed one removes the chunks it wrote.

use std::fmt::Write as _;
use std::io::Read;
use std::sync::Arc;

use oss_blob::{BlobError, BlobResult, ChunkSource};
use oss_rest::{JSON, Response, RestError};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{MlService, bad, fresh_id, now_millis, refuse};

/// The bytes of one chunk blob; a 4 GiB file is 256 of them, far under the 4096 allowed.
const CHUNK_BYTES: u64 = 16 << 20;
/// The functions a model fetched by URL may have.
const FUNCTIONS: [&str; 3] = ["TEXT_EMBEDDING", "SPARSE_ENCODING", "TEXT_SIMILARITY"];

/// One chunk of a download as a blob's source, hashing what passes through it.
struct Piece<'a> {
    reader: &'a mut dyn Read,
    hash: &'a mut Sha256,
    len: u64,
    left: u64,
}

impl ChunkSource for Piece<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
        let want = usize::try_from(self.left).map_or(buf.len(), |l| l.min(buf.len()));
        let Some(window) = buf.get_mut(..want) else {
            return Ok(0);
        };
        if window.is_empty() {
            return Ok(0);
        }
        let n = self
            .reader
            .read(window)
            .map_err(|_| BlobError::Stream("the model download failed"))?;
        if n == 0 {
            return Err(BlobError::Stream("the model file ended early"));
        }
        if let Some(read) = window.get(..n) {
            self.hash.update(read);
        }
        // ARITH: n is at most `want`, which is at most `left`.
        #[allow(clippy::arithmetic_side_effects)]
        {
            self.left -= n as u64;
        }
        Ok(n)
    }

    fn rewind(&mut self) -> BlobResult<()> {
        Err(BlobError::Stream("a download cannot restart"))
    }
}

/// What a download task registers.
struct Job {
    task: String,
    id: String,
    url: String,
    hash: String,
    model: Map<String, Value>,
}

/// Marks a task failed if its thread ends without having finished it (a panic).
struct Unfinished {
    service: Arc<MlService>,
    task: String,
    done: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.done {
            self.service
                .fail_task(&self.task, "the registration stopped unexpectedly");
        }
    }
}

fn hex_of(bytes: &[u8]) -> String {
    // ALLOC: two symbols a byte of a 32-byte digest.
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        write!(out, "{b:02x}").ok();
    }
    out
}

impl MlService {
    fn fail_task(&self, task: &str, error: &str) {
        self.tasks.update(task, |t| {
            t.insert("state".into(), json!("FAILED"));
            // ALLOC: error path; one message.
            t.insert("error".into(), json!(error));
        });
    }

    /// A model registered with a `url`: validated here, fetched by a task.
    pub(super) fn register_by_url(
        &self,
        body: &Map<String, Value>,
        function: &str,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.require_runtime()?;
        let text = |k: &str| {
            body.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let url = text("url").ok_or_else(|| bad("model url is null"))?;
        let hash = text("model_content_hash_value")
            .ok_or_else(|| bad("Model content hash can't be null"))?;
        let function = function.to_uppercase();
        if !FUNCTIONS.contains(&function.as_str()) {
            return Err(refuse(
                501,
                "not_implemented",
                // ALLOC: error path; one message.
                format!("models with function [{function}] are not served by this node yet"),
            ));
        }
        let me = self
            .me
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| refuse(500, "ml_store_failure", "the service is shutting down"))?;
        let name = text("name").ok_or_else(|| bad("model name is null"))?;
        let id = fresh_id()?;
        let task = fresh_id()?;
        let t = now_millis();
        let mut model = Map::new();
        model.insert("name".into(), json!(name));
        model.insert("model_id".into(), json!(id));
        model.insert("algorithm".into(), json!(function));
        model.insert("model_version".into(), json!("1"));
        model.insert("created_time".into(), json!(t));
        model.insert("is_hidden".into(), json!(false));
        for key in ["model_format", "model_config", "model_content_hash_value"] {
            if let Some(v) = body.get(key) {
                model.insert(key.into(), v.clone());
            }
        }
        let mut record = Map::new();
        record.insert("task_type".into(), json!("REGISTER_MODEL"));
        record.insert("function_name".into(), json!(function));
        record.insert("state".into(), json!("RUNNING"));
        record.insert("worker_node".into(), json!([self.node_id]));
        record.insert("create_time".into(), json!(t));
        record.insert("last_update_time".into(), json!(t));
        record.insert("is_async".into(), json!(true));
        if !self.tasks.start(&task, record) {
            return Err(refuse(
                429,
                "es_rejected_execution_exception",
                "too many model registrations are running on this node",
            ));
        }
        let job = Job {
            task: task.clone(),
            id,
            // ALLOC: one copy of the URL and the hash a task, at most 32 running.
            url: url.to_owned(),
            hash: hash.to_lowercase(),
            model,
        };
        let spawned = std::thread::Builder::new()
            .name("ml-register".into())
            .spawn(move || me.run_register(job));
        if spawned.is_err() {
            self.fail_task(&task, "the registration could not start");
            return Err(refuse(
                500,
                "ml_store_failure",
                "the registration could not start",
            ));
        }
        let out = json!({"task_id": task, "status": "CREATED"});
        resp.send(200, JSON, out.to_string().as_bytes())
    }

    fn run_register(self: Arc<Self>, job: Job) {
        let mut guard = Unfinished {
            service: Arc::clone(&self),
            task: job.task.clone(),
            done: false,
        };
        match self.fetch_model(&job) {
            Ok(()) => self.tasks.update(&job.task, |t| {
                t.insert("state".into(), json!("COMPLETED"));
                t.insert("model_id".into(), json!(job.id));
            }),
            Err(e) => self.fail_task(&job.task, &e),
        }
        guard.done = true;
    }

    /// Downloads, checks and records the model; on any failure the chunks written are removed.
    fn fetch_model(&self, job: &Job) -> Result<(), String> {
        if !self.trusted_url.allows(&job.url) {
            return Err("URL can't match trusted url regex".to_owned());
        }
        let mut download = self.outbound.download(&job.url).map_err(|f| f.reason)?;
        let mut hash = Sha256::new();
        // ALLOC: one buffer a running task, buffer_bytes, at most 32 tasks.
        let mut buf = vec![0u8; self.buffer_bytes];
        let mut done = Map::new();
        let mut left = download.len;
        let mut number = 0u64;
        while left > 0 {
            let len = left.min(CHUNK_BYTES);
            let mut piece = Piece {
                reader: &mut *download.reader,
                hash: &mut hash,
                len,
                left: len,
            };
            let key = self.chunk_key(&job.id, number);
            // The key is recorded first so a half-written chunk is removed too.
            done.insert(number.to_string(), json!(len));
            if let Err(e) = self.store.put(&key, &mut piece, &mut buf) {
                self.drop_chunks(&job.id, &done);
                return Err(e.to_string());
            }
            // ARITH: the chunks of a file of at most 4 GiB are at most 256.
            #[allow(clippy::arithmetic_side_effects)]
            {
                left -= len;
                number += 1;
            }
        }
        if hex_of(&hash.finalize()) != job.hash {
            self.drop_chunks(&job.id, &done);
            return Err(
                "Model content hash can't match original hash value when registering model"
                    .to_owned(),
            );
        }
        let mut model = job.model.clone();
        model.insert("model_state".into(), json!("REGISTERED"));
        model.insert("total_chunks".into(), json!(number));
        model.insert("chunks_uploaded".into(), Value::Object(done.clone()));
        model.insert("model_content_size_in_bytes".into(), json!(download.len));
        model.insert("last_updated_time".into(), json!(now_millis()));
        let mut marker = vec![0u8; self.buffer_bytes];
        self.write_model(&job.id, &model, true, &mut marker)
            .map_err(|_| {
                self.drop_chunks(&job.id, &done);
                "the model could not be recorded".to_owned()
            })
    }

    fn drop_chunks(&self, id: &str, done: &Map<String, Value>) {
        for number in done.keys().filter_map(|k| k.parse::<u64>().ok()) {
            self.store.delete(&self.chunk_key(id, number)).ok();
        }
    }
}
