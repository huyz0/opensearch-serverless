//! `oss-torch-worker`: loads one TorchScript model and answers `forward` calls on stdin and
//! stdout in the frames of `crates/ml/src/torch_proto.rs` (docs/adr/0096). It ends when its
//! stdin closes, so a node that dies takes its workers with it.

use std::io::{self, BufReader, BufWriter};

mod model;
// The file is shared with the node, which uses the half this worker does not.
#[allow(dead_code)]
#[path = "../../../crates/ml/src/torch_proto.rs"]
mod proto;
mod serve;

fn main() {
    let stdin = BufReader::new(io::stdin().lock());
    let stdout = BufWriter::new(io::stdout().lock());
    match serve::run(stdin, stdout, &model::load) {
        Ok(()) => {}
        Err(e) => {
            // The node reads stderr into its error text.
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
