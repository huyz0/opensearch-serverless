//! `RecoveryResponse`: the source's answer to `start_recovery` and
//! `reestablish_recovery`, with what each phase moved and how long it took.
//!
//! Ported from `server/src/main/java/org/opensearch/indices/recovery/RecoveryResponse.java`
//! at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::recovery::request::{read_strings, read_vlongs, write_strings, write_vlongs};

const WHAT: &str = "a recovery response";

/// `RecoveryResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryResponse {
    /// The files copied.
    pub phase1_file_names: Vec<String>,
    /// Their lengths (a list of its own on the wire).
    pub phase1_file_sizes: Vec<i64>,
    /// The files the target held already.
    pub phase1_existing_file_names: Vec<String>,
    /// Their lengths.
    pub phase1_existing_file_sizes: Vec<i64>,
    /// The bytes of every file of the commit.
    pub phase1_total_size: i64,
    /// The bytes the target held already.
    pub phase1_existing_total_size: i64,
    /// The file copy's time, in milliseconds.
    pub phase1_time_millis: i64,
    /// The file copy's wait on the rate limit, in milliseconds.
    pub phase1_throttling_wait_millis: i64,
    /// How long the engine took to start on the target, in milliseconds.
    pub start_time_millis: i64,
    /// Operations replayed.
    pub phase2_operations: i32,
    /// The replay's time, in milliseconds.
    pub phase2_time_millis: i64,
}

impl RecoveryResponse {
    /// `RecoveryResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let response = Self {
            phase1_file_names: read_strings(input)?,
            phase1_file_sizes: read_vlongs(input)?,
            phase1_existing_file_names: read_strings(input)?,
            phase1_existing_file_sizes: read_vlongs(input)?,
            phase1_total_size: input.vlong(WHAT)?,
            phase1_existing_total_size: input.vlong(WHAT)?,
            phase1_time_millis: input.vlong(WHAT)?,
            phase1_throttling_wait_millis: input.vlong(WHAT)?,
            start_time_millis: input.vlong(WHAT)?,
            phase2_operations: input.vint(WHAT)?,
            phase2_time_millis: input.vlong(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(response)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative size or time.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_strings(&self.phase1_file_names, out)?;
        write_vlongs(&self.phase1_file_sizes, out)?;
        write_strings(&self.phase1_existing_file_names, out)?;
        write_vlongs(&self.phase1_existing_file_sizes, out)?;
        out.vlong(self.phase1_total_size)?;
        out.vlong(self.phase1_existing_total_size)?;
        out.vlong(self.phase1_time_millis)?;
        out.vlong(self.phase1_throttling_wait_millis)?;
        out.vlong(self.start_time_millis)?;
        out.vint(self.phase2_operations)?;
        out.vlong(self.phase2_time_millis)?;
        Ok(())
    }
}
