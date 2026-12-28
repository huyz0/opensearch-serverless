//! A training run's bound, refusals and result, over shards that are plain
//! vectors.

use oss_format::{ModelEncoder, parse_model};
use oss_mem::BudgetConfig;

use super::*;
use crate::knn_train_request::Pq;

fn run(
    source: &dyn ShardVectors,
    budget: &MemoryBudget,
    request: &TrainRequest,
) -> Result<Vec<u8>, JobError> {
    reserve(budget, request)?.execute(source)
}

struct Fake {
    shards: Vec<Vec<f32>>,
}

impl ShardVectors for Fake {
    fn shards(&self) -> Vec<u32> {
        (0..u32::try_from(self.shards.len()).unwrap()).collect()
    }
    fn sample(&self, shard: u32, reservoir: &mut Reservoir) -> Result<(), String> {
        let rows = self.shards.get(shard as usize).ok_or("no such shard")?;
        for v in rows.as_chunks::<4>().0 {
            reservoir.offer(v);
        }
        Ok(())
    }
}

fn request(nlist: u32, pq: Option<Pq>) -> TrainRequest {
    TrainRequest {
        training_index: "t".into(),
        training_field: "v".into(),
        dimension: 4,
        space: "l2".into(),
        nlist,
        nprobes: 1,
        pq,
        description: String::new(),
        max_training_vectors: 10_000_000,
        search_size: 10_000,
    }
}

fn budget(training: usize) -> MemoryBudget {
    let config = BudgetConfig::new(1 << 30)
        .with_pool(Pool::Training, training)
        .expect("fits");
    MemoryBudget::new(&config)
}

fn points(centres: &[[f32; 4]], per: usize, salt: u32) -> Vec<f32> {
    let mut out = Vec::new();
    let mut state = salt;
    for c in centres {
        for _ in 0..per {
            for x in c {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                out.push(x + ((state >> 16) as f32 / 65_536.0 - 0.5) * 0.1);
            }
        }
    }
    out
}

const CENTRES: [[f32; 4]; 3] = [[0.0; 4], [10.0; 4], [-10.0, 10.0, -10.0, 10.0]];
const POOL: usize = 64 << 20;

// docs/specs/knn-plugin-api AC-22
#[test]
fn a_run_trains_over_every_shard_and_gives_its_memory_back() {
    let source = Fake {
        shards: vec![points(&CENTRES, 40, 1), points(&CENTRES, 40, 2)],
    };
    let budget = budget(POOL);
    let blob = run(&source, &budget, &request(3, None)).unwrap();
    let view = parse_model(&blob).unwrap();
    assert_eq!(view.header().nlist, 3);
    assert_eq!(view.header().encoder, ModelEncoder::Flat);
    assert_eq!(budget.in_use(Pool::Training), 0);
}

// docs/specs/knn-plugin-api AC-22
#[test]
fn a_pq_run_trains_codebooks() {
    let source = Fake {
        shards: vec![points(&CENTRES, 200, 3)],
    };
    let pq = Some(Pq { m: 2, code_size: 8 });
    let blob = run(&source, &budget(POOL), &request(3, pq)).unwrap();
    assert_eq!(
        parse_model(&blob).unwrap().header().encoder,
        ModelEncoder::Pq { m: 2 }
    );
}

// docs/specs/knn-plugin-api AC-22
#[test]
fn a_pool_that_cannot_hold_the_run_refuses_it_before_reading() {
    struct Never;
    impl ShardVectors for Never {
        fn shards(&self) -> Vec<u32> {
            panic!("a refused run reads nothing");
        }
        fn sample(&self, _: u32, _: &mut Reservoir) -> Result<(), String> {
            unreachable!()
        }
    }
    match run(&Never, &budget(1 << 20), &request(3, None)) {
        Err(JobError::Memory { needed, message }) => {
            assert!(needed > 1 << 20);
            assert!(message.contains("serverless.knn.training_mb"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

// docs/specs/knn-plugin-api AC-22
#[test]
fn a_pool_with_less_free_than_the_run_needs_refuses_it() {
    let budget = budget(POOL);
    let source = Fake { shards: Vec::new() };
    let (_, _, needed) = plan(&request(3, None), POOL).unwrap();
    let held = budget
        .try_reserve(Pool::Training, POOL - needed + 1)
        .unwrap();
    match run(&source, &budget, &request(3, None)) {
        Err(JobError::Memory { needed: n, message }) => {
            assert_eq!(n, needed);
            assert!(message.contains("free"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    drop(held);
}

// docs/specs/knn-plugin-api AC-22
#[test]
fn points_per_centroid_are_cut_to_what_the_pool_allows_and_refused_below_39() {
    let full = plan(&request(100, None), usize::MAX).unwrap();
    assert_eq!(full.1, 256);
    assert_eq!(full.0, 256 * 100);
    let cut = plan(&request(100, None), full.2 - 1).unwrap();
    assert!(cut.1 < 256 && cut.1 >= 39, "{cut:?}");
    assert!(cut.2 < full.2);
    let floor = plan(&request(100, None), bound(39 * 100, 4, 100, false)).unwrap();
    assert_eq!(floor.1, 39);
    assert!(plan(&request(100, None), bound(39 * 100, 4, 100, false) - 1).is_err());
}

// docs/specs/knn-plugin-api AC-22
#[test]
fn the_sample_is_capped_by_the_request_and_a_pq_run_samples_for_256_centroids() {
    let mut capped = request(3, None);
    capped.max_training_vectors = 50;
    assert_eq!(plan(&capped, usize::MAX).unwrap().0, 50);
    let pq = Some(Pq { m: 2, code_size: 8 });
    assert_eq!(plan(&request(3, pq), usize::MAX).unwrap().0, 256 * 256);
    assert!(bound(100, 4, 3, true) > bound(100, 4, 3, false));
}

// docs/specs/knn-plugin-api AC-22
#[test]
fn an_unsupported_space_a_failed_read_and_too_few_vectors_are_told_apart() {
    let mut cosine = request(3, None);
    cosine.space = "cosinesimil".into();
    let source = Fake {
        shards: vec![points(&CENTRES, 10, 4)],
    };
    assert!(matches!(
        run(&source, &budget(POOL), &cosine),
        Err(JobError::Unsupported(_))
    ));
    struct Broken;
    impl ShardVectors for Broken {
        fn shards(&self) -> Vec<u32> {
            vec![0]
        }
        fn sample(&self, _: u32, _: &mut Reservoir) -> Result<(), String> {
            Err("boom".into())
        }
    }
    assert_eq!(
        run(&Broken, &budget(POOL), &request(3, None)),
        Err(JobError::Failed("boom".into()))
    );
    let few = Fake {
        shards: vec![points(&CENTRES[..1], 2, 5)],
    };
    match run(&few, &budget(POOL), &request(3, None)) {
        Err(JobError::Failed(m)) => assert!(m.contains("at least as large"), "{m}"),
        other => panic!("{other:?}"),
    }
}
