//! `view`: named views over index patterns. Kept at 3.10.0 only so a
//! state from an older node decodes; 3.10.0 has no API that writes one.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/ViewMetadata.java`
//! and `cluster/metadata/View.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::{read_list, read_string_map, write_list, write_string_map};
use super::value::{MapValue, Value};
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;

/// One view (`View`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The name.
    pub name: String,
    /// The description, when set.
    pub description: Option<String>,
    /// Created, epoch milliseconds.
    pub created_at: i64,
    /// Last modified, epoch milliseconds.
    pub modified_at: i64,
    /// The index patterns it targets, in Java's sorted order.
    pub targets: Vec<String>,
}

/// A name, an absent description, two zlongs and a count.
const VIEW_MIN: usize = 5;

impl View {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string("a view's name")?,
            description: input.optional_string("a view's description")?,
            created_at: input.zlong("a view's created time")?,
            modified_at: input.zlong("a view's modified time")?,
            targets: read_list(input, 1, "a view's targets", |i| {
                Ok(i.string("a view's target")?)
            })?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.optional_string(self.description.as_deref())?;
        out.zlong(self.created_at)?;
        out.zlong(self.modified_at)?;
        write_list(out, &self.targets, |o, t| Ok(o.string(t)?))
    }
}

/// `ViewMetadata`: the views, by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Views {
    /// The views.
    pub views: Map<String, View>,
}

impl Value for Views {
    const NAME: &'static str = "view";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            views: read_string_map(input, VIEW_MIN, "views", View::read)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.views, |o, v| v.write(o))
    }
}

impl MapValue for Views {
    type Entry = View;

    fn entries(&self) -> &Map<String, View> {
        &self.views
    }

    fn from_entries(views: Map<String, View>) -> Self {
        Self { views }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<View, StateError> {
        View::read(input)
    }

    fn write_entry(entry: &View, out: &mut Output<'_>) -> Result<(), StateError> {
        entry.write(out)
    }
}
