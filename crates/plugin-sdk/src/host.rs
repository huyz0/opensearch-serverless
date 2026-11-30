//! The typed handle over the host table a plugin was started with.

use std::ffi::c_void;

use oss_ext::c_abi::{HostAllocFn, HostCallFn, HostFreeFn, OssBuf, OssSlice};
use oss_ext::host::HostError;

/// The host's operations, as granted to this plugin. A capability the policy
/// did not grant answers [`HostError::Denied`].
#[derive(Clone, Copy, Debug)]
pub struct Host {
    ctx: usize,
    call: HostCallFn,
    // Kept for the host allocator the SDK installs later.
    #[allow(dead_code)]
    alloc: HostAllocFn,
    #[allow(dead_code)]
    free: HostFreeFn,
}

impl Host {
    pub(crate) fn new(
        ctx: *mut c_void,
        call: HostCallFn,
        alloc: HostAllocFn,
        free: HostFreeFn,
    ) -> Self {
        Self {
            ctx: ctx as usize,
            call,
            alloc,
            free,
        }
    }

    /// Runs the host operation `op` with `input`, answering at most `max_out`
    /// bytes. Valid only inside a call: the host ties the table's context to
    /// the call that is running.
    ///
    /// # Errors
    ///
    /// [`HostError`]: the operation is unknown, denied, over budget, or its
    /// answer is over `max_out`.
    pub fn call(&self, op: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, HostError> {
        let mut out = vec![0u8; max_out]; // ALLOC: the ceiling the plugin chose for this answer.
        let mut buf = OssBuf {
            ptr: out.as_mut_ptr(),
            cap: max_out,
            len: 0,
        };
        let code = (self.call)(
            self.ctx as *mut c_void,
            OssSlice {
                ptr: op.as_ptr(),
                len: op.len(),
            },
            OssSlice {
                ptr: input.as_ptr(),
                len: input.len(),
            },
            &raw mut buf,
        );
        if let Some(e) = HostError::from_code(code) {
            return Err(e);
        }
        let written = usize::try_from(code).map_err(|_| HostError::Failed)?;
        if written > max_out {
            return Err(HostError::Failed);
        }
        out.truncate(written);
        Ok(out)
    }
}
