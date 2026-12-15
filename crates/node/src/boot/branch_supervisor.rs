//! Parent-side process supervision for live branch deployments.
use super::*;
use std::process::Command;
pub(super) fn run(
    store: Arc<dyn BlobStore>,
    base: &str,
    mut args: impl Iterator<Item = String>,
    usage: &str,
) -> Result<(), String> {
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    let mut next = args.next();
    let host = if next.as_deref() == Some("--host") {
        let host = args.next().ok_or(usage)?;
        next = args.next();
        Some(host)
    } else {
        None
    };
    if let Some(action) = next {
        if action != "access" {
            return Err(usage.into());
        }
        command.args(["branch", "access"]);
        for _ in 0..4 {
            command.arg(args.next().ok_or(usage)?);
        }
        if args.next().is_some() {
            return Err(usage.into());
        }
    }
    let result = LiveStore::access_at(store, base)
        .and_then(|a| match host {
            Some(id) => a.supervise_host(&mut command, &id),
            None => a.supervise(&mut command),
        })
        .map_err(|e| e.to_string())?;
    if !result.success() {
        return Err(format!("supervised child exited with {result}"));
    }
    Ok(())
}
