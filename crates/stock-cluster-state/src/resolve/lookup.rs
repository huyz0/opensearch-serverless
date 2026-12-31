//! `Metadata.getIndicesLookup`: every index, alias and data stream by
//! name, sorted, built once per resolution from the state.

use std::collections::BTreeMap;

use crate::customs::data_streams::DataStreams;
use crate::metadata::index::IndexMetadata;
use crate::state::ClusterState;

/// `IndexMetadata.State.CLOSE`'s id.
pub(super) const CLOSED: u8 = 1;

/// `IndexAbstraction`: what one name stands for.
#[derive(Debug)]
pub(super) enum Abstraction<'s> {
    /// A concrete index.
    Index(&'s IndexMetadata),
    /// An alias, its indices and whether it is hidden.
    Alias {
        indices: Vec<&'s IndexMetadata>,
        hidden: bool,
    },
    /// A data stream and its backing indices.
    DataStream { indices: Vec<&'s IndexMetadata> },
}

impl<'s> Abstraction<'s> {
    /// The indices it stands for.
    pub(super) fn indices(&self) -> &[&'s IndexMetadata] {
        match self {
            Self::Index(index) => std::slice::from_ref(index),
            Self::Alias { indices, .. } | Self::DataStream { indices } => indices,
        }
    }

    /// `isHidden`: an index's `index.hidden`, an alias's `is_hidden`; a
    /// data stream never.
    pub(super) fn hidden(&self) -> bool {
        match self {
            Self::Index(index) => index.settings.get("index.hidden") == Some("true"),
            Self::Alias { hidden, .. } => *hidden,
            Self::DataStream { .. } => false,
        }
    }

    /// `Type.getDisplayName`.
    pub(super) fn display_name(&self) -> &'static str {
        match self {
            Self::Index(_) => "concrete index",
            Self::Alias { .. } => "alias",
            Self::DataStream { .. } => "data_stream",
        }
    }
}

/// The names of one state.
pub(super) struct Lookup<'s> {
    names: BTreeMap<&'s str, Abstraction<'s>>,
    state: &'s ClusterState,
}

impl<'s> Lookup<'s> {
    /// `buildIndicesLookup` over `state`.
    pub(super) fn of(state: &'s ClusterState) -> Self {
        let metadata = &state.metadata;
        // ALLOC: one entry per index, alias and data stream of the state,
        // once per resolution.
        let mut names = BTreeMap::new();
        let streams = metadata
            .customs
            .get("data_stream")
            .and_then(|c| c.as_any().downcast_ref::<DataStreams>());
        if let Some(streams) = streams.filter(|_| metadata.indices.iter().len() > 0) {
            for (name, stream) in streams.data_streams.iter() {
                let indices = stream
                    .indices
                    .iter()
                    .filter_map(|i| metadata.indices.get(i.name.as_str()).map(AsRef::as_ref))
                    .collect();
                names.insert(name.as_str(), Abstraction::DataStream { indices });
            }
        }
        for (name, index) in metadata.indices.iter() {
            let index: &IndexMetadata = index.as_ref();
            names.insert(name.as_str(), Abstraction::Index(index));
            for (alias, alias_metadata) in index.aliases.iter() {
                let entry = names.entry(alias.as_str()).or_insert(Abstraction::Alias {
                    indices: Vec::new(),
                    hidden: alias_metadata.is_hidden == Some(true),
                });
                if let Abstraction::Alias { indices, .. } = entry {
                    indices.push(index);
                }
            }
        }
        Self { names, state }
    }

    /// What `name` stands for.
    pub(super) fn get(&self, name: &str) -> Option<&Abstraction<'s>> {
        self.names.get(name)
    }

    /// Every name, sorted.
    pub(super) fn iter(&self) -> impl Iterator<Item = (&'s str, &Abstraction<'s>)> {
        self.names.iter().map(|(k, v)| (*k, v))
    }

    /// The state's indices, in its order.
    pub(super) fn indices(&self) -> impl Iterator<Item = &'s IndexMetadata> {
        self.state.metadata.indices.iter().map(|(_, i)| i.as_ref())
    }
}
