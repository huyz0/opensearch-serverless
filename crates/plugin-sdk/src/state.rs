//! Tenant-scoped state operations over the SDK host handle.

use oss_ext::state::{MAX_KEY_BYTES, MAX_VALUE_BYTES, decode_found, encode_key, encode_put};

use crate::{Host, HostError, StatePut};

impl Host {
    /// Read a state key with a value of at most `max_value_bytes`.
    ///
    /// # Errors
    ///
    /// The key or requested bound is invalid, the value exceeds the bound,
    /// or the host refuses the operation.
    pub fn state_get(
        &self,
        key: &str,
        max_value_bytes: usize,
    ) -> Result<Option<Vec<u8>>, HostError> {
        check_key(key)?;
        if max_value_bytes > MAX_VALUE_BYTES {
            return Err(HostError::TooLarge);
        }
        let reply = self.call(
            "state.get",
            &encode_key(key),
            max_value_bytes.saturating_add(1),
        )?;
        decode_found(&reply).map_err(|_| HostError::Failed)
    }

    /// Store a value. Returns false when the key already exists and
    /// `put.if_absent` is true.
    ///
    /// # Errors
    ///
    /// The key or value is out of bounds, or the host refuses the operation.
    pub fn state_put(&self, put: &StatePut) -> Result<bool, HostError> {
        check_key(&put.key)?;
        if put.value.len() > MAX_VALUE_BYTES {
            return Err(HostError::TooLarge);
        }
        flag(&self.call("state.put", &encode_put(put), 1)?)
    }

    /// Delete a key. Returns whether the value was present.
    ///
    /// # Errors
    ///
    /// The key is out of bounds, or the host refuses the operation.
    pub fn state_delete(&self, key: &str) -> Result<bool, HostError> {
        check_key(key)?;
        flag(&self.call("state.delete", &encode_key(key), 1)?)
    }
}

fn check_key(key: &str) -> Result<(), HostError> {
    if key.is_empty() {
        return Err(HostError::Invalid);
    }
    if key.len() > MAX_KEY_BYTES {
        return Err(HostError::TooLarge);
    }
    Ok(())
}

fn flag(reply: &[u8]) -> Result<bool, HostError> {
    match reply {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(HostError::Failed),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use oss_ext::c_abi::{OssBuf, OssSlice};

    use super::*;

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn missing(_: *mut c_void, _: OssSlice, _: OssSlice, _: *mut OssBuf) -> i32 {
        CALLS.fetch_add(1, Ordering::Relaxed);
        1 // One zero byte in the host's zero-initialized buffer.
    }

    #[test]
    fn state_helpers_bound_inputs_before_calling_and_preserve_missing_values() {
        let host = Host::new(std::ptr::null_mut(), missing);
        let key = "k".repeat(MAX_KEY_BYTES);
        assert_eq!(host.state_get(&key, MAX_VALUE_BYTES), Ok(None));
        assert_eq!(host.state_delete(&key), Ok(false));
        let mut put = StatePut {
            key: key.clone(),
            value: vec![7; MAX_VALUE_BYTES],
            if_absent: true,
        };
        assert_eq!(host.state_put(&put), Ok(false));
        assert_eq!(CALLS.load(Ordering::Relaxed), 3);
        put.value.push(0);
        assert_eq!(host.state_put(&put), Err(HostError::TooLarge));
        assert_eq!(
            host.state_get(&key, MAX_VALUE_BYTES.saturating_add(1)),
            Err(HostError::TooLarge)
        );
        assert_eq!(
            host.state_delete(&format!("{key}k")),
            Err(HostError::TooLarge)
        );
        assert_eq!(host.state_delete(""), Err(HostError::Invalid));
        assert_eq!(CALLS.load(Ordering::Relaxed), 3);
        assert_eq!(flag(&[1]), Ok(true));
        assert_eq!(flag(&[2]), Err(HostError::Failed));
    }
}
