//! The two diff shapes every part of a cluster state uses: a complete diff
//! (the whole value after, or none for unchanged) and a map diff (deleted
//! keys, per-key diffs, upserted values).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/AbstractDiffable.java`
//! (`CompleteDiff`) and `DiffableUtils.java` (`MapDiff`, `JdkMapDiff`) at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Map;
use crate::wire::vec_for;

/// `AbstractDiffable.CompleteDiff`: a boolean, then the value after when
/// it changed.
#[derive(Debug, Clone, PartialEq)]
pub struct CompleteDiff<T>(pub Option<T>);

impl<T: Clone> CompleteDiff<T> {
    /// Reads a complete diff whose value `read` decodes.
    ///
    /// # Errors
    ///
    /// As the stream reads and as `read`.
    pub fn read<'a>(
        input: &mut Input<'a>,
        read: impl FnOnce(&mut Input<'a>) -> Result<T, StateError>,
    ) -> Result<Self, StateError> {
        if input.bool("a complete diff")? {
            Ok(Self(Some(read(input)?)))
        } else {
            Ok(Self(None))
        }
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes and as `write`.
    pub fn write(
        &self,
        out: &mut Output<'_>,
        write: impl FnOnce(&mut Output<'_>, &T) -> Result<(), StateError>,
    ) -> Result<(), StateError> {
        match &self.0 {
            None => Ok(out.bool(false)?),
            Some(value) => {
                out.bool(true)?;
                write(out, value)
            }
        }
    }

    /// The value after: the one carried, else `before`.
    pub fn apply(&self, before: &T) -> T {
        self.0.as_ref().unwrap_or(before).clone()
    }
}

/// `DiffableUtils.MapDiff`: keys deleted, keys whose value changed by a
/// diff, and keys set to a whole value, each list in wire order.
#[derive(Debug, Clone, PartialEq)]
pub struct MapDiff<K, V, D> {
    /// Keys removed.
    pub deletes: Vec<K>,
    /// Keys changed by a diff of their value.
    pub diffs: Vec<(K, D)>,
    /// Keys added or replaced whole.
    pub upserts: Vec<(K, V)>,
}

/// How a map diff reads and writes its keys, values and value diffs.
pub trait MapDiffCodec<K, V, D> {
    /// Reads a key.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read_key(&self, input: &mut Input<'_>) -> Result<K, StateError>;
    /// Writes a key.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write_key(&self, out: &mut Output<'_>, key: &K) -> Result<(), StateError>;
    /// Reads a whole value for `key`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read_value(&self, input: &mut Input<'_>, key: &K) -> Result<V, StateError>;
    /// Writes a whole value.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write_value(&self, out: &mut Output<'_>, value: &V) -> Result<(), StateError>;
    /// Reads a value's diff for `key`; values that have none (a string
    /// set) refuse.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read_diff(&self, input: &mut Input<'_>, key: &K) -> Result<D, StateError>;
    /// Writes a value's diff.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write_diff(&self, out: &mut Output<'_>, diff: &D) -> Result<(), StateError>;
    /// The value after `diff`, from the one before (none when the key was
    /// absent, which Java would fail on too).
    ///
    /// # Errors
    ///
    /// [`StateError::DiffMismatch`] when the diff does not apply.
    fn apply(&self, diff: &D, before: Option<&V>) -> Result<V, StateError>;
}

const WHAT: &str = "a map diff";

impl<K: std::hash::Hash + Eq + Clone, V: Clone, D> MapDiff<K, V, D> {
    /// Reads a map diff.
    ///
    /// # Errors
    ///
    /// As the stream reads and the codec.
    pub fn read(
        input: &mut Input<'_>,
        codec: &impl MapDiffCodec<K, V, D>,
    ) -> Result<Self, StateError> {
        let n = input.count(1, WHAT)?;
        let mut deletes = vec_for(n);
        for _ in 0..n {
            deletes.push(codec.read_key(input)?);
        }
        let n = input.count(1, WHAT)?;
        let mut diffs = vec_for(n);
        for _ in 0..n {
            let key = codec.read_key(input)?;
            let diff = codec.read_diff(input, &key)?;
            diffs.push((key, diff));
        }
        let n = input.count(1, WHAT)?;
        let mut upserts = vec_for(n);
        for _ in 0..n {
            let key = codec.read_key(input)?;
            let value = codec.read_value(input, &key)?;
            upserts.push((key, value));
        }
        Ok(Self {
            deletes,
            diffs,
            upserts,
        })
    }

    /// Writes it.
    ///
    /// # Errors
    ///
    /// As the stream writes and the codec.
    pub fn write(
        &self,
        out: &mut Output<'_>,
        codec: &impl MapDiffCodec<K, V, D>,
    ) -> Result<(), StateError> {
        out.count(self.deletes.len())?;
        for key in &self.deletes {
            codec.write_key(out, key)?;
        }
        out.count(self.diffs.len())?;
        for (key, diff) in &self.diffs {
            codec.write_key(out, key)?;
            codec.write_diff(out, diff)?;
        }
        out.count(self.upserts.len())?;
        for (key, value) in &self.upserts {
            codec.write_key(out, key)?;
            codec.write_value(out, value)?;
        }
        Ok(())
    }

    /// The map after: deletes, then diffs, then upserts, as `JdkMapDiff.apply`.
    ///
    /// # Errors
    ///
    /// As the codec's `apply`.
    pub fn apply(
        &self,
        before: &Map<K, V>,
        codec: &impl MapDiffCodec<K, V, D>,
    ) -> Result<Map<K, V>, StateError> {
        let mut map = before.clone();
        for key in &self.deletes {
            map.remove(key);
        }
        for (key, diff) in &self.diffs {
            let after = codec.apply(diff, map.get(key))?;
            map.insert(key.clone(), after);
        }
        for (key, value) in &self.upserts {
            map.insert(key.clone(), value.clone());
        }
        Ok(map)
    }
}

/// Reads a `String` key (`getStringKeySerializer`).
///
/// # Errors
///
/// As the stream reads.
pub fn read_string_key(input: &mut Input<'_>) -> Result<String, StateError> {
    Ok(input.string("a map key")?)
}

/// Writes a `String` key.
///
/// # Errors
///
/// As the stream writes.
pub fn write_string_key(out: &mut Output<'_>, key: &str) -> Result<(), StateError> {
    Ok(out.string(key)?)
}

/// Reads an `int` key as `getVIntKeySerializer` does at 3.10.0: four bytes,
/// big-endian, not a vint. Java's `VIntKeySerializer.INSTANCE` is declared
/// as `new IntKeySerializer()` (`DiffableUtils.java`), so the "vint" key of
/// the in-sync allocation ids diff is a plain int on the wire.
///
/// # Errors
///
/// As the stream reads.
pub fn read_int_key(input: &mut Input<'_>) -> Result<i32, StateError> {
    Ok(input.int("a map key")?)
}

/// Writes an `int` key, as [`read_int_key`] reads it.
///
/// # Errors
///
/// As the stream writes.
pub fn write_int_key(out: &mut Output<'_>, key: i32) -> Result<(), StateError> {
    Ok(out.int(key)?)
}

/// A map diff codec for `String` keys whose values change by
/// [`CompleteDiff`] (`DiffableValueReader` over an `AbstractDiffable`).
pub struct CompleteMapCodec<T> {
    /// Reads a value.
    pub read: fn(&mut Input<'_>) -> Result<T, StateError>,
    /// Writes a value.
    pub write: fn(&T, &mut Output<'_>) -> Result<(), StateError>,
}

impl<T: Clone> MapDiffCodec<String, T, CompleteDiff<T>> for CompleteMapCodec<T> {
    fn read_key(&self, input: &mut Input<'_>) -> Result<String, StateError> {
        read_string_key(input)
    }
    fn write_key(&self, out: &mut Output<'_>, key: &String) -> Result<(), StateError> {
        write_string_key(out, key)
    }
    fn read_value(&self, input: &mut Input<'_>, _: &String) -> Result<T, StateError> {
        (self.read)(input)
    }
    fn write_value(&self, out: &mut Output<'_>, value: &T) -> Result<(), StateError> {
        (self.write)(value, out)
    }
    fn read_diff(&self, input: &mut Input<'_>, _: &String) -> Result<CompleteDiff<T>, StateError> {
        CompleteDiff::read(input, |i| (self.read)(i))
    }
    fn write_diff(&self, out: &mut Output<'_>, diff: &CompleteDiff<T>) -> Result<(), StateError> {
        diff.write(out, |o, v| (self.write)(v, o))
    }
    fn apply(&self, diff: &CompleteDiff<T>, before: Option<&T>) -> Result<T, StateError> {
        match (&diff.0, before) {
            (Some(after), _) => Ok(after.clone()),
            (None, Some(before)) => Ok(before.clone()),
            (None, None) => Err(StateError::mismatch(
                "a map",
                "an unchanged diff for a missing key",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// String keys, int values, diffs that add to the value.
    struct Adds;

    impl MapDiffCodec<String, i32, i32> for Adds {
        fn read_key(&self, input: &mut Input<'_>) -> Result<String, StateError> {
            read_string_key(input)
        }
        fn write_key(&self, out: &mut Output<'_>, key: &String) -> Result<(), StateError> {
            write_string_key(out, key)
        }
        fn read_value(&self, input: &mut Input<'_>, _: &String) -> Result<i32, StateError> {
            Ok(input.int("v")?)
        }
        fn write_value(&self, out: &mut Output<'_>, value: &i32) -> Result<(), StateError> {
            Ok(out.int(*value)?)
        }
        fn read_diff(&self, input: &mut Input<'_>, _: &String) -> Result<i32, StateError> {
            Ok(input.vint("d")?)
        }
        fn write_diff(&self, out: &mut Output<'_>, diff: &i32) -> Result<(), StateError> {
            Ok(out.vint(*diff)?)
        }
        fn apply(&self, diff: &i32, before: Option<&i32>) -> Result<i32, StateError> {
            let before = before.ok_or_else(|| StateError::mismatch("a test map", "no value"))?;
            before
                .checked_add(*diff)
                .ok_or_else(|| StateError::mismatch("a test map", "overflow"))
        }
    }

    fn map(entries: &[(&str, i32)]) -> Map<String, i32> {
        entries.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    }

    #[test]
    fn a_map_diff_round_trips_and_applies_in_java_order() {
        let diff = MapDiff {
            deletes: vec!["gone".to_owned()],
            diffs: vec![("kept".to_owned(), 5)],
            upserts: vec![("new".to_owned(), 9), ("kept".to_owned(), 1)],
        };
        let mut buf = Vec::new();
        diff.write(&mut Output::new(&mut buf, 1 << 20), &Adds)
            .unwrap();
        let mut input = Input::new(&buf);
        let back = MapDiff::read(&mut input, &Adds).unwrap();
        assert_eq!(back, diff);
        assert_eq!(input.remaining(), 0);
        let after = back
            .apply(&map(&[("gone", 1), ("kept", 2)]), &Adds)
            .unwrap();
        // The upsert lands after the diff, as Java applies them.
        assert_eq!(after, map(&[("kept", 1), ("new", 9)]));
        let missing = MapDiff::<String, i32, i32> {
            deletes: vec![],
            diffs: vec![("none".to_owned(), 1)],
            upserts: vec![],
        };
        assert!(missing.apply(&map(&[]), &Adds).is_err());
    }

    #[test]
    fn keys_have_the_bytes_java_writes() {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 64);
        write_int_key(&mut out, 1).unwrap();
        write_string_key(&mut out, "ab").unwrap();
        // The int key is four bytes, as Java's IntKeySerializer writes it, then a string.
        assert_eq!(buf, [0, 0, 0, 1, 2, b'a', b'b']);
        let mut input = Input::new(&buf);
        assert_eq!(read_int_key(&mut input).unwrap(), 1);
        assert_eq!(read_string_key(&mut input).unwrap(), "ab");
    }

    #[test]
    fn a_map_diff_has_the_bytes_java_writes() {
        let diff = MapDiff {
            deletes: vec!["d".to_owned()],
            diffs: vec![("k".to_owned(), 2)],
            upserts: vec![("u".to_owned(), 3)],
        };
        let mut buf = Vec::new();
        diff.write(&mut Output::new(&mut buf, 64), &Adds).unwrap();
        // deletes: 1, "d"; diffs: 1, "k", vint 2; upserts: 1, "u", int 3.
        assert_eq!(buf, [1, 1, b'd', 1, 1, b'k', 2, 1, 1, b'u', 0, 0, 0, 3]);
    }

    #[test]
    fn a_complete_diff_carries_the_value_or_keeps_the_old_one() {
        let changed = CompleteDiff(Some(3));
        let unchanged = CompleteDiff::<i32>(None);
        for diff in [&changed, &unchanged] {
            let mut buf = Vec::new();
            diff.write(&mut Output::new(&mut buf, 64), |o, v| Ok(o.int(*v)?))
                .unwrap();
            let back = CompleteDiff::read(&mut Input::new(&buf), |i| Ok(i.int("v")?)).unwrap();
            assert_eq!(&back, diff);
        }
        assert_eq!(changed.apply(&1), 3);
        assert_eq!(unchanged.apply(&1), 1);
        assert!(MapDiff::read(&mut Input::new(&[5]), &Adds).is_err());
    }
}
