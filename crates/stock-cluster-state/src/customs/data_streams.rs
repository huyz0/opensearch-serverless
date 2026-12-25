//! `data_stream`: data streams and their backing indices.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/DataStreamMetadata.java`
//! and `DataStream.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::{Index, read_list, read_string_map, write_list, write_string_map};
use super::value::{MapValue, Value};
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;

/// One data stream (`DataStream`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataStream {
    /// Its name.
    pub name: String,
    /// Its timestamp field's name.
    pub timestamp_field: String,
    /// Its backing indices, oldest first.
    pub indices: Vec<Index>,
    /// Its generation.
    pub generation: i64,
}

/// Two strings, a count and a vlong.
const DATA_STREAM_MIN: usize = 4;

impl DataStream {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string("a data stream's name")?,
            timestamp_field: input.string("a data stream's timestamp field")?,
            indices: read_list(input, 2, "a data stream's indices", Index::read)?,
            generation: input.vlong("a data stream's generation")?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.string(&self.timestamp_field)?;
        write_list(out, &self.indices, |o, i| i.write(o))?;
        Ok(out.vlong(self.generation)?)
    }
}

/// `DataStreamMetadata`: the data streams, by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DataStreams {
    /// The data streams.
    pub data_streams: Map<String, DataStream>,
}

impl Value for DataStreams {
    const NAME: &'static str = "data_stream";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            data_streams: read_string_map(
                input,
                DATA_STREAM_MIN,
                "data streams",
                DataStream::read,
            )?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.data_streams, |o, d| d.write(o))
    }
}

impl MapValue for DataStreams {
    type Entry = DataStream;

    fn entries(&self) -> &Map<String, DataStream> {
        &self.data_streams
    }

    fn from_entries(data_streams: Map<String, DataStream>) -> Self {
        Self { data_streams }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<DataStream, StateError> {
        DataStream::read(input)
    }

    fn write_entry(entry: &DataStream, out: &mut Output<'_>) -> Result<(), StateError> {
        entry.write(out)
    }
}
