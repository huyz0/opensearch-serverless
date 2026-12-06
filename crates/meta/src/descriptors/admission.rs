//! Descriptor lookups that charge decoded data before parsing it.

use oss_format::NameRecord;

use super::{DescriptorStore, MetaError, Resolution, Target, prefix, published, resolution};

impl DescriptorStore {
    /// Reads one register, admits scratch for its decoded fields, then
    /// resolves the published record. Admission runs before decoding.
    ///
    /// # Errors
    ///
    /// Returns a refused admission or a lookup or decode error via `map_error`.
    pub fn resolve_admitted<'b, E>(
        &self,
        name: &str,
        buf: &'b mut [u8],
        admit: impl FnOnce(usize) -> Result<(), E>,
        map_error: impl Fn(MetaError) -> E,
    ) -> Result<Resolution<'b>, E> {
        let Some((generation, bytes)) = self.read_value(name, buf).map_err(&map_error)? else {
            return Ok(Resolution {
                generation: oss_blob::register::ABSENT_GENERATION,
                target: Target::Absent,
            });
        };
        let value = prefix(buf, bytes);
        let scratch = NameRecord::decode_scratch(value)
            .map_err(MetaError::from)
            .map_err(&map_error)?;
        admit(scratch)?;
        resolution(generation, value)
            .map(published)
            .map_err(map_error)
    }
}
