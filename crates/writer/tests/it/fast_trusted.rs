//! The fast path's documents go to the engine without its schema check in a
//! release build (`Shard::write_block`, `trusted`). This is the proof that
//! the check would never have refused one: a generated corpus of every value
//! shape the plan reads, indexed through `Shard::index` and replaced by id,
//! in a debug build, where the engine still runs the check and returns its
//! refusal. A release run of this file proves nothing and is not the gate:
//! `cargo test` is.

// ARITH: generator counters are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

/// A small deterministic generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const WORDS: &[&str] = &[
    "alpha",
    "beta",
    "gamma",
    "the",
    "the",
    "the",
    "error",
    "ünïcode",
    "日本語",
    "x",
    "",
    "a\"quote",
    "back\\slash",
    "tab\there",
    "nl\nline",
    "ctrl\u{1}",
    "😀 emoji",
];

fn text(rng: &mut Rng) -> String {
    let n = rng.below(40);
    let words: Vec<&str> = (0..n)
        .map(|_| WORDS[rng.below(WORDS.len() as u64) as usize])
        .collect();
    words.join(" ")
}

fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A document whose fields hold one type each, in any count and order, with
/// repeats, empties, nulls, arrays and long values.
fn document(rng: &mut Rng) -> String {
    let mut fields: Vec<String> = Vec::new();
    // Absent about a fifth of the time.
    macro_rules! put {
        ($rng:ident, $name:expr, $value:expr) => {{
            let value: String = $value;
            let name: String = String::from($name);
            if $rng.below(5) != 0 {
                fields.push(format!("{}:{value}", json_string(&name)));
            }
        }};
    }
    put!(rng, "body", json_string(&text(rng)));
    put!(rng, "level", json_string(WORDS[rng.below(6) as usize]));
    put!(rng, "host", json_string(&format!("web-{}", rng.below(30))));
    put!(rng, "status", rng.below(600).to_string());
    put!(
        rng,
        "bytes",
        ((rng.next() >> 1) >> rng.below(60)).to_string()
    );
    put!(
        rng,
        "took",
        format!("{}.{}", rng.below(1000), rng.below(100))
    );
    put!(rng, "ok", (rng.below(2) == 0).to_string());
    put!(rng, "nothing", "null".to_string());
    put!(
        rng,
        "when",
        json_string(&format!(
            "2026-12-01T{:02}:{:02}:00Z",
            rng.below(24),
            rng.below(60)
        ))
    );
    let n = rng.below(6);
    let tags: Vec<String> = (0..n)
        .map(|_| json_string(WORDS[rng.below(WORDS.len() as u64) as usize]))
        .collect();
    put!(rng, "tags", format!("[{}]", tags.join(",")));
    if rng.below(8) == 0 {
        put!(rng, "long", json_string(&"word ".repeat(2000)));
    }
    if rng.below(4) == 0 {
        let name = format!("extra_{}", rng.below(5));
        put!(rng, name.clone(), json_string(&text(rng)));
    }
    format!("{{{}}}", fields.join(","))
}

fn run(mapping: &[u8], seed: u64) {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut shard = Shard::new(
        &dir,
        w,
        Mapping::parse(mapping).expect("mapping"),
        1,
        Box::new(|| 0),
    )
    .expect("shard");
    let mut rng = Rng(seed);
    for i in 0..3_000u64 {
        // A third rewrite an id already written, the soft-update path.
        let id = if rng.below(3) == 0 {
            rng.below(i + 1)
        } else {
            i
        };
        let source = document(&mut rng);
        if let Err(e) = shard.index(
            &format!("id-{id}"),
            source.as_bytes(),
            false,
            &Expect::default(),
        ) {
            panic!("doc {i} {source}: {e:?}");
        }
    }
    shard.refresh().expect("refresh");
}

#[test]
fn fast_documents_pass_the_schema_check_under_a_dynamic_mapping() {
    if !cfg!(debug_assertions) {
        // The engine checks only in a debug build; a release run proves nothing.
        return;
    }
    run(br#"{"properties":{}}"#, 0x9E37_79B9_7F4A_7C15);
}

#[test]
fn fast_documents_pass_the_schema_check_under_an_explicit_mapping() {
    if !cfg!(debug_assertions) {
        // The engine checks only in a debug build; a release run proves nothing.
        return;
    }
    run(
        br#"{"properties":{"body":{"type":"text"},"level":{"type":"keyword"},"host":{"type":"keyword"},"status":{"type":"integer"},"bytes":{"type":"long"},"took":{"type":"float"},"ok":{"type":"boolean"},"when":{"type":"date"},"tags":{"type":"keyword"},"long":{"type":"text"}}}"#,
        0xD1B5_4A32_D192_ED03,
    );
}
