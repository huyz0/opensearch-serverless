//! Keep small node packs in fixed buffers while the writer streams them.
//! A cache hit still requires a fresh lookup of the exact record.
use super::*;
use oss_mem::{MemoryBudget, Pool};
use std::sync::{MutexGuard, Weak};

const SIZE: usize = 32 * 1024;
pub(super) struct Block {
    record: Weak<Record>,
    bytes: Vec<u8>,
}
pub(super) struct Packs {
    _charge: oss_mem::Reservation,
    slots: Vec<Mutex<Arc<Block>>>,
}
pub(super) struct Capture<'a>(MutexGuard<'a, Arc<Block>>);
impl Capture<'_> {
    pub fn bytes(&mut self) -> Option<&mut Vec<u8>> {
        let block = Arc::get_mut(&mut self.0)?;
        block.record = Weak::new();
        block.bytes.clear();
        Some(&mut block.bytes)
    }
    pub fn finish(mut self, record: &Arc<Record>) {
        if let Some(block) = Arc::get_mut(&mut self.0)
            && block.bytes.len() as u64 == record.len
        {
            block.record = Arc::downgrade(record);
        }
    }
}
impl Packs {
    pub fn new(budget: &MemoryBudget) -> Option<Self> {
        const UNIT: usize =
            SIZE + size_of::<Mutex<Arc<Block>>>() + size_of::<Block>() + 2 * size_of::<usize>();
        let n = (budget.limit(Pool::PageCache) / 64)
            .checked_div(UNIT)?
            .min(64);
        if n == 0 {
            return None;
        }
        let charge = budget
            .try_reserve(Pool::PageCache, n.checked_mul(UNIT)?)
            .ok()?;
        // ALLOC: at most 64 charged pack slots.
        let mut slots = Vec::with_capacity(n);
        for _ in 0..n {
            // ALLOC: one fixed 32 KiB buffer per reserved slot.
            slots.push(Mutex::new(Arc::new(Block {
                record: Weak::new(),
                bytes: Vec::with_capacity(SIZE),
            })));
        }
        Some(Self {
            _charge: charge,
            slots,
        })
    }

    fn slot(&self, base: &str, r: &Record) -> Option<&Mutex<Arc<Block>>> {
        if r.len == 0 || r.len > SIZE as u64 || r.generation != 0 {
            return None;
        }
        let key = r.key.strip_prefix(base)?.strip_prefix("packs/")?;
        let (node, rest) = key.split_once("/e=")?;
        let (epoch, ordinal) = rest.split_once('/')?;
        let offset = crate::murmur3(&[node, epoch]).cast_unsigned();
        let hash = ordinal.parse::<u64>().ok()?.wrapping_add(u64::from(offset));
        let i = hash.checked_rem(self.slots.len() as u64)?;
        self.slots.get(usize::try_from(i).ok()?)
    }
    pub fn capture(&self, base: &str, r: &Record) -> Option<Capture<'_>> {
        // A reader keeps its buffer until its sink finishes. If it is
        // busy, skip the entire capture, including the commit callback.
        let mut slot = self.slot(base, r)?.try_lock().ok()?;
        Arc::get_mut(&mut slot)?;
        Some(Capture(slot))
    }

    pub fn find(&self, base: &str, r: &Arc<Record>) -> Option<Arc<Block>> {
        let block = self.slot(base, r)?.try_lock().ok()?;
        (block.record.as_ptr() == Arc::as_ptr(r)).then(|| Arc::clone(&block))
    }
}
impl Block {
    pub fn stream(
        &self,
        start: u64,
        len: u64,
        chunk: usize,
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let size = self.bytes.len() as u64;
        if start >= size {
            return Err(BlobError::InvalidRange);
        }
        let end = start.saturating_add(len).min(size);
        let slice = &self.bytes
            [usize::try_from(start).map_err(|_| BAD)?..usize::try_from(end).map_err(|_| BAD)?];
        for part in slice.chunks(chunk) {
            sink.accept(part)?;
        }
        Ok(GetOutcome {
            object_len: size,
            bytes: slice.len() as u64,
        })
    }
}
