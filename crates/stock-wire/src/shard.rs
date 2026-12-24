//! `Index` and `ShardId` as stock writes them.
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/index/Index.java`
//! and `.../index/shard/ShardId.java` at 3.10.0: the stream constructors and
//! `writeTo`.

use oss_transport::stream::{Input, Output};

use crate::Error;

/// An index: its name and its UUID.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Index {
    /// The index name.
    pub name: String,
    /// The index UUID, `_na_` where stock does not know it.
    pub uuid: String,
}

impl Index {
    /// `Index(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`Input::string`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let name = input.string("an index name")?;
        let uuid = input.string("an index uuid")?;
        Ok(Self { name, uuid })
    }

    /// `Index.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.name)?;
        out.string(&self.uuid)?;
        Ok(())
    }
}

/// A shard of an index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShardId {
    /// The index.
    pub index: Index,
    /// The shard number. Stock does not check its sign, so neither does
    /// the codec.
    pub id: i32,
}

impl ShardId {
    /// `ShardId(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`Index::read`] and [`Input::vint`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let index = Index::read(input)?;
        let id = input.vint("a shard number")?;
        Ok(Self { index, id })
    }

    /// `ShardId.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.index.write(out)?;
        out.vint(self.id)?;
        Ok(())
    }

    /// `readOptionalWriteable(ShardId::new)`: a flag, then the shard.
    ///
    /// # Errors
    ///
    /// As [`ShardId::read`].
    pub fn read_optional(input: &mut Input<'_>) -> Result<Option<Self>, Error> {
        if input.bool("an optional shard id")? {
            Self::read(input).map(Some)
        } else {
            Ok(None)
        }
    }

    /// `writeOptionalWriteable(shardId)`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write_optional(shard: Option<&Self>, out: &mut Output<'_>) -> Result<(), Error> {
        match shard {
            None => out.bool(false)?,
            Some(shard) => {
                out.bool(true)?;
                shard.write(out)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shard() -> ShardId {
        ShardId {
            index: Index {
                name: "logs".to_owned(),
                uuid: "u1".to_owned(),
            },
            id: 300,
        }
    }

    #[test]
    fn a_shard_id_is_its_index_then_a_vint() {
        let mut buf = Vec::new();
        shard().write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
        assert_eq!(buf, [4, b'l', b'o', b'g', b's', 2, b'u', b'1', 0xac, 0x02]);
        let mut input = Input::new(&buf);
        assert_eq!(ShardId::read(&mut input).unwrap(), shard());
        assert_eq!(input.remaining(), 0);
    }

    #[test]
    fn an_optional_shard_id_is_flagged() {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 10);
        ShardId::write_optional(None, &mut out).unwrap();
        ShardId::write_optional(Some(&shard()), &mut out).unwrap();
        assert_eq!(buf[0], 0);
        assert_eq!(buf[1], 1);
        let mut input = Input::new(&buf);
        assert_eq!(ShardId::read_optional(&mut input).unwrap(), None);
        assert_eq!(ShardId::read_optional(&mut input).unwrap(), Some(shard()));
        assert!(ShardId::read(&mut Input::new(&buf[2..6])).is_err());
    }
}
