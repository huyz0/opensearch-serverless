//! `repositories`: the snapshot repositories registered.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/RepositoriesMetadata.java`,
//! `RepositoryMetadata.java` and `CryptoMetadata.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::{read_list, write_list};
use super::value::Value;
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::wire::settings::Settings;

/// A repository's encryption key provider (`CryptoMetadata`).
#[derive(Debug, Clone, PartialEq)]
pub struct CryptoMetadata {
    /// The key provider's name.
    pub key_provider_name: String,
    /// The key provider's type.
    pub key_provider_type: String,
    /// Its settings.
    pub settings: Settings,
}

/// One repository (`RepositoryMetadata`).
#[derive(Debug, Clone, PartialEq)]
pub struct Repository {
    /// The name.
    pub name: String,
    /// The type (`fs`, `s3`...).
    pub kind: String,
    /// Its settings.
    pub settings: Settings,
    /// The safe repository generation.
    pub generation: i64,
    /// The pending repository generation.
    pub pending_generation: i64,
    /// Its encryption, when set.
    pub crypto: Option<CryptoMetadata>,
}

/// A repository is at least two empty strings, empty settings, two longs
/// and an absent crypto flag.
const REPOSITORY_MIN: usize = 20;

impl Repository {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string("a repository's name")?,
            kind: input.string("a repository's type")?,
            settings: Settings::read(input)?,
            generation: input.long("a repository's generation")?,
            pending_generation: input.long("a repository's pending generation")?,
            crypto: if input.bool("a repository's crypto")? {
                Some(CryptoMetadata {
                    key_provider_name: input.string("a key provider's name")?,
                    key_provider_type: input.string("a key provider's type")?,
                    settings: Settings::read(input)?,
                })
            } else {
                None
            },
        })
    }

    fn write(out: &mut Output<'_>, repository: &Self) -> Result<(), StateError> {
        out.string(&repository.name)?;
        out.string(&repository.kind)?;
        repository.settings.write(out)?;
        out.long(repository.generation)?;
        out.long(repository.pending_generation)?;
        match &repository.crypto {
            None => Ok(out.bool(false)?),
            Some(crypto) => {
                out.bool(true)?;
                out.string(&crypto.key_provider_name)?;
                out.string(&crypto.key_provider_type)?;
                crypto.settings.write(out)
            }
        }
    }
}

/// `RepositoriesMetadata`: the repositories, in registration order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Repositories {
    /// The repositories.
    pub repositories: Vec<Repository>,
}

impl Value for Repositories {
    const NAME: &'static str = "repositories";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            repositories: read_list(input, REPOSITORY_MIN, "repositories", Repository::read)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_list(out, &self.repositories, Repository::write)
    }
}
