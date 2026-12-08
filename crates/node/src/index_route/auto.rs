//! The index a write that names none makes.

use oss_coordinator::indices::admin::check_name;
use oss_coordinator::indices::create::parse;
use oss_meta::Target;
use oss_rest::RestError;

use super::{Caller, IndexService, refusal, refuse};

impl crate::auto_create::Creator for IndexService {
    fn create(&self, caller: &mut Caller<'_>, index: &str) -> Result<(), RestError> {
        // A name no create takes is not made: the write's 404 stands.
        if check_name(index, true).is_err() {
            return Err(refuse(404, "index_not_found_exception", "no such index"));
        }
        let asked = parse(1, None).map_err(refusal)?;
        match self.create_as(caller, index, asked) {
            Ok(_) => Ok(()),
            Err(e) => {
                // ALLOC: one read buffer, only when a create failed.
                let mut buf = vec![0u8; self.buffer_bytes];
                match self.descriptors.resolve(index, &mut buf) {
                    Ok(held) if !matches!(held.target, Target::Absent) => Ok(()),
                    _ => Err(e),
                }
            }
        }
    }
}
