//! The index a write that names none makes.

use oss_coordinator::indices::admin::check_name;
use oss_coordinator::indices::create::parse;
use oss_meta::Target;
use oss_rest::RestError;

use super::{Caller, IndexService, refusal};

impl crate::doc_route::auto_create::Creator for IndexService {
    fn create(&self, caller: &mut Caller<'_>, index: &str) -> Result<(), RestError> {
        // A name no create takes is not made: the write's 404 stands.
        if check_name(index, true).is_err() {
            return Err(not_found(index));
        }
        let asked = parse(1, None).map_err(refusal)?;
        match self.create_as(caller, index, asked) {
            Ok(_) => Ok(()),
            Err(e) => {
                caller.scratch.reserve(self.buffer_bytes)?;
                // ALLOC: one read buffer, only when a create failed; reserved above.
                let mut buf = vec![0u8; self.buffer_bytes];
                let present = matches!(
                    self.descriptors.resolve(index, &mut buf),
                    Ok(held) if !matches!(held.target, Target::Absent)
                );
                drop(buf);
                caller.scratch.release(self.buffer_bytes);
                if present { Ok(()) } else { Err(e) }
            }
        }
    }
}

/// The 404 a write to a name that is not made answers, as an item of a bulk gives it.
fn not_found(index: &str) -> RestError {
    use oss_rest::{Exception, Meta};
    // ALLOC: error path; the name, a few times.
    let exception = Exception::new(
        "index_not_found_exception",
        format!("no such index [{index}]"),
    )
    .with_meta("index", Meta::Str(index.to_owned()))
    .with_meta("resource.id", Meta::Str(index.to_owned()))
    .with_meta("resource.type", Meta::Str("index_expression".into()))
    .with_meta("index_uuid", Meta::Str("_na_".into()));
    RestError::exception(404, exception)
}
