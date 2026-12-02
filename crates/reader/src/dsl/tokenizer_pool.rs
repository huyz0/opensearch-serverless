//! The tokenizers a thread keeps between uses.

use oss_rest::json::Tokenizer;

use super::source::tokenizer;

thread_local! {
    /// Tokenizers a thread has finished with, reset and ready for the next.
    // ALLOC: empty; holds at most `KEPT_TOKENIZERS` tokenizers.
    static TOKENIZERS: std::cell::RefCell<Vec<Tokenizer>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The tokenizers a thread keeps between uses.
const KEPT_TOKENIZERS: usize = 2;

/// A [`tokenizer`] taken from the thread's pool, so the one allocation of
/// its buffers (about 54 KB) is shared by every document a thread reads.
/// Dropping it resets it and puts it back.
pub struct PooledTokenizer(Option<Tokenizer>);

/// A reset tokenizer from the thread's pool, or a new one.
pub fn pooled_tokenizer() -> PooledTokenizer {
    let kept = TOKENIZERS.with(|pool| pool.borrow_mut().pop());
    PooledTokenizer(Some(kept.unwrap_or_else(tokenizer)))
}

impl std::ops::Deref for PooledTokenizer {
    type Target = Tokenizer;
    fn deref(&self) -> &Tokenizer {
        self.0.as_ref().expect("held until dropped")
    }
}

impl std::ops::DerefMut for PooledTokenizer {
    fn deref_mut(&mut self) -> &mut Tokenizer {
        self.0.as_mut().expect("held until dropped")
    }
}

impl Drop for PooledTokenizer {
    fn drop(&mut self) {
        if let Some(mut t) = self.0.take() {
            t.reset();
            // A pool torn down with its thread just drops the tokenizer.
            let _ = TOKENIZERS.try_with(|pool| {
                let mut pool = pool.borrow_mut();
                if pool.len() < KEPT_TOKENIZERS {
                    pool.push(t);
                }
            });
        }
    }
}
