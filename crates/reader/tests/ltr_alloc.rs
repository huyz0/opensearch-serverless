//! Scoring a hit with a learning to rank model allocates nothing
//! (docs/specs/ltr/SPEC.md, AC-13), for every evaluator. Its own binary,
//! because the counting allocator is process-wide.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use oss_reader::ltr::Evaluator;
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const XGBOOST: &str = include_str!("../../../fixtures/ltr/xgboost-binary-logistic-model.json");
const RANKLIB: &str = "## LambdaMART\n## No. of trees = 2\n## Learning rate = 0.1\n\n<ensemble>\n\
 <tree id=\"1\" weight=\"0.5\">\n  <split>\n   <feature> 1 </feature>\n   <threshold> 0.5 </threshold>\n\
   <split pos=\"left\">\n    <output> -1.0 </output>\n   </split>\n\
   <split pos=\"right\">\n    <output> 4.0 </output>\n   </split>\n  </split>\n </tree>\n\
 <tree id=\"2\" weight=\"2.0\">\n  <split>\n   <feature> 2 </feature>\n   <threshold> 1.0 </threshold>\n\
   <split pos=\"left\">\n    <output> 0.25 </output>\n   </split>\n\
   <split pos=\"right\">\n    <output> 0.75 </output>\n   </split>\n  </split>\n </tree>\n</ensemble>\n";
const FOREST: &str = "## Random Forests\n## No. of bags = 2\n<ensemble><tree id=\"1\" weight=\"1.0\"><split><output> 2.0 </output></split></tree></ensemble><ensemble><tree id=\"1\" weight=\"1.0\"><split><output> 4.0 </output></split></tree></ensemble>";

#[test]
fn scoring_a_hit_allocates_nothing() {
    let names = |n: usize| -> Vec<String> { (1..=n).map(|i| format!("f{i}")).collect() };
    let models = [
        ("model/linear", r#"{"f1":2.0,"f2":-1.0}"#, 2),
        ("model/xgboost+json", XGBOOST, 4),
        (
            "model/xgboost+json",
            r#"[{"nodeid":0,"depth":0,"split":"f1","split_condition":1,"yes":4,"no":8,"missing":8,
            "children":[{"nodeid":4,"leaf":2},{"nodeid":8,"leaf":5}]}]"#,
            1,
        ),
        ("model/ranklib", RANKLIB, 2),
        ("model/ranklib", FOREST, 1),
    ]
    .map(|(kind, definition, n)| {
        Evaluator::parse(kind, definition, &names(n)).expect("the model parses")
    });
    let vectors: [&[f32]; 3] = [
        &[0.1, 0.9, 0.3, 0.5],
        &[f32::NAN, 0.5, f32::NAN, 0.5],
        &[0.7, 2.0, 0.1, f32::NAN],
    ];
    // The counter is process-wide, so the test harness's own threads can
    // allocate inside one window. Scoring that allocates does so in every
    // window, so the quietest of several windows is the scoring alone.
    let mut sum = 0.0f32;
    let mut quietest = u64::MAX;
    for _ in 0..8 {
        let window = PeakWindow::start(&ALLOC);
        for _ in 0..1_000 {
            for m in &models {
                for v in vectors {
                    sum += m.score(v);
                }
            }
        }
        quietest = quietest.min(window.allocated_bytes() as u64);
        if quietest == 0 {
            break;
        }
    }
    assert_eq!(quietest, 0, "scoring 15,000 hits called the allocator");
    assert!(sum.is_finite());
}
