//! A plugin library written with the SDK: it does what its input says, so a
//! test can drive the SDK's exports through the loader.
//!
//! Inputs: `echo:<bytes>` answers the bytes; `host:<op>` asks the host and
//! answers what it said or the error's name; `fail` answers an invalid
//! argument with a detail; `panic` panics. A `lifecycle` event answers nothing.

use oss_plugin_sdk::{Failure, Host, Plugin, Status, export_plugin};

/// The plugin's heap comes from the host's allocator, charged to its pool.
#[global_allocator]
static ALLOCATOR: oss_plugin_sdk::HostAllocator = oss_plugin_sdk::HostAllocator::new();

struct SdkEcho {
    host: Host,
}

impl Plugin for SdkEcho {
    const MANIFEST: &'static str = r#"{"plugin":{"id":"sdkecho","version":"1.0.0","api":"1.0","threading":"concurrent","allocator":"host"},"points":[{"name":"rest","version":1},{"name":"lifecycle","version":1}]}"#;

    fn start(host: Host) -> Result<Self, Failure> {
        Ok(Self { host })
    }

    fn call(&self, point: u32, input: &[u8]) -> Result<Vec<u8>, Failure> {
        // The second point of the manifest, `lifecycle`: an event is taken and answers nothing.
        if point == 1 {
            return Ok(Vec::new());
        }
        if let Some(rest) = input.strip_prefix(b"echo:") {
            return Ok(rest.to_vec());
        }
        if let Some(op) = input.strip_prefix(b"host:") {
            let op =
                std::str::from_utf8(op).map_err(|_| Failure::new(Status::InvalidArgument, "op"))?;
            return match self.host.call(op, b"", 64) {
                Ok(answer) => Ok(answer),
                Err(e) => Ok(format!("{e:?}").into_bytes()),
            };
        }
        match input {
            b"fail" => Err(Failure::new(Status::InvalidArgument, "no good")),
            b"panic" => panic!("the plugin panicked on purpose"),
            _ => Err(Failure::new(Status::Unsupported, "")),
        }
    }
}

export_plugin!(SdkEcho);
