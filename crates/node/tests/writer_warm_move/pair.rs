//! The warm-move rig: node-1 holding an index placed on node-2, and node-2
//! answering its prepares and its word that the head was handed over.

use super::*;

/// How node-2 answers a prepare.
#[derive(Clone, Copy)]
pub(crate) enum Answer {
    /// As its role answers.
    Role,
    Refuse,
    Fail,
}

/// Routes whose placement gives every shard to node-2 once `placed` is set,
/// whose forward applies a group on node-2's role, and whose prepare asks
/// node-2's role, or refuses, or fails, as `answer` says.
struct Warm {
    inner: DescriptorRoutes,
    two: Arc<OnceLock<Arc<WriterRole>>>,
    forwarded: Arc<AtomicUsize>,
    placed: Arc<AtomicBool>,
    answer: Answer,
    /// node-1's role, and a write it takes before node-2 is asked: one
    /// landing between the holder's first publish and its quiesce.
    one: Arc<OnceLock<Arc<WriterRole>>>,
    write_first: Arc<AtomicBool>,
    /// Set: the answer of the next PUT after node-2 prepares (the head's
    /// transfer, when nothing is owed) is lost after it lands.
    lose_transfer: Arc<AtomicBool>,
    store: Arc<Emulator>,
    /// Set: node-1's word that the head was handed over reaches node-2's
    /// role; clear, it reaches no one, as with a peer that does not know it.
    tell: Arc<AtomicBool>,
    /// The readers node-1 named in its last prepare.
    readers: Arc<Mutex<Vec<String>>>,
}

impl Routes for Warm {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.inner.index(name)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        if self.placed.load(Ordering::Relaxed) {
            Owner::Node("node-2".into())
        } else {
            Owner::Local
        }
    }

    fn forward(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        assert_eq!(node, "node-2");
        self.forwarded.fetch_add(group.len(), Ordering::Relaxed);
        self.two
            .get()
            .expect("node-2 is up")
            .apply_group(index, shard, group)
    }

    fn prepare_remote(
        &self,
        node: &str,
        index: (&str, &str),
        shard: u32,
        term: i64,
        generation: i64,
        readers: Vec<String>,
    ) -> PrepareOutcome {
        assert_eq!(node, "node-2");
        self.readers.lock().expect("lock").clone_from(&readers);
        if self.write_first.swap(false, Ordering::Relaxed) {
            let one = self.one.get().expect("node-1 is up");
            assert!(matches!(
                write_in(one, index.0, "between"),
                ItemResult::Written { .. }
            ));
        }
        let answer = match self.answer {
            Answer::Role => match self
                .two
                .get()
                .expect("node-2 is up")
                .prepare(index, shard, term, generation)
            {
                Ok(id) => PrepareOutcome::Ready(id),
                Err(why) => PrepareOutcome::Refused(why),
            },
            Answer::Refuse => PrepareOutcome::Refused("no room".into()),
            Answer::Fail => PrepareOutcome::Failed("timed out".into()),
        };
        if self.lose_transfer.swap(false, Ordering::Relaxed) {
            self.store.lose_response_next(S3Op::Put, 1);
        }
        answer
    }

    fn handed_remote(
        &self,
        node: &str,
        index: (&str, &str),
        shard: u32,
        head: &[u8],
        generation: i64,
    ) -> bool {
        assert_eq!(node, "node-2");
        self.tell.load(Ordering::Relaxed)
            && self.two.get().expect("node-2 is up").take_handed(
                index,
                shard,
                head,
                u64::try_from(generation).ok(),
            )
    }
}

pub(crate) struct Pair {
    pub(crate) c: Cluster,
    pub(crate) one: Node,
    pub(crate) two: Node,
    pub(crate) forwarded: Arc<AtomicUsize>,
    pub(crate) pool: MemoryBudget,
    pub(crate) name: String,
    pub(crate) write_first: Arc<AtomicBool>,
    pub(crate) lose_transfer: Arc<AtomicBool>,
    pub(crate) tell: Arc<AtomicBool>,
    pub(crate) readers: Arc<Mutex<Vec<String>>>,
}

impl Pair {
    pub(crate) fn uuid(&self) -> String {
        format!("u{}", self.name)
    }

    pub(crate) fn info(&self) -> IndexInfo {
        self.one.role.index_info(&self.name).expect("the index")
    }

    pub(crate) fn term(&self) -> i64 {
        let mut buf = vec![0u8; 1 << 16];
        let read = self
            .c
            .store
            .read_register(&shard_head_key("", &self.name, 0), &mut buf)
            .expect("reads")
            .expect("a head");
        ShardHead::parse(&buf[..read.len]).expect("parses").term
    }

    pub(crate) fn pass(&self) -> usize {
        self.one
            .role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1")
    }
}

/// node-1 holding one index placed on node-2, written once, and node-2
/// beside it, its standbys charged to a pool, answering prepares as
/// `answer` says.
pub(crate) fn pair(answer: Answer) -> Pair {
    let name = placed_on("node-2", 1).remove(0);
    let c = cluster();
    create(&c, &name, &format!("u{name}"));
    let two_slot = Arc::new(OnceLock::new());
    let forwarded = Arc::new(AtomicUsize::new(0));
    let placed = Arc::new(AtomicBool::new(false));
    let one_slot = Arc::new(OnceLock::new());
    let write_first = Arc::new(AtomicBool::new(false));
    let store: Arc<dyn BlobStore> = c.store.clone();
    let (slot, count, flag) = (
        Arc::clone(&two_slot),
        Arc::clone(&forwarded),
        Arc::clone(&placed),
    );
    let (one_at, first) = (Arc::clone(&one_slot), Arc::clone(&write_first));
    let lose_transfer = Arc::new(AtomicBool::new(false));
    let tell = Arc::new(AtomicBool::new(true));
    let told = Arc::clone(&tell);
    let readers = Arc::new(Mutex::new(Vec::new()));
    let named = Arc::clone(&readers);
    let (lose, emulator) = (Arc::clone(&lose_transfer), Arc::clone(&c.store));
    let one = node_routed(
        &c,
        "node-1",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-1",
            1,
            1 << 20,
        )),
        move |inner| {
            Arc::new(Warm {
                inner,
                two: slot,
                forwarded: count,
                placed: flag,
                answer,
                one: one_at,
                write_first: first,
                lose_transfer: lose,
                store: emulator,
                tell: told,
                readers: named,
            })
        },
    );
    one.role.set_hand_back(true);
    one_slot.set(Arc::clone(&one.role)).ok();
    assert!(matches!(
        write_in(&one.role, &name, "0"),
        ItemResult::Written { .. }
    ));
    placed.store(true, Ordering::Relaxed);
    let store: Arc<dyn BlobStore> = c.store.clone();
    let two = node(
        &c,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-2",
            1,
            1 << 20,
        )),
    );
    let pool = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::OpenIndexes, 64 << 20)
            .expect("fits"),
    );
    two.role.set_standby_budget(&pool);
    two_slot.set(Arc::clone(&two.role)).ok();
    Pair {
        c,
        one,
        two,
        forwarded,
        pool,
        name,
        write_first,
        lose_transfer,
        tell,
        readers,
    }
}
