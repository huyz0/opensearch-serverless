//! The plugin manifest: what a plugin says about itself, parsed by one strict
//! parser whatever tier delivers it
//! ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! section 2).
//!
//! Exact keys, no duplicates, every value checked before it is kept, every
//! refusal naming the key. A caller's tier is judged by [`Manifest::for_tier`]
//! after the parse, so the same bytes are refused for the same reason by every
//! loader.

use crate::MAX_DESCRIPTOR_BYTES;
use crate::capability::{Budget, Capability, MAX_BUDGET};
use crate::catalogue::{Determinism, Tier, point};
use crate::descriptor::{DescriptorError, Limits, Members, limits, pair, path, triple};
use crate::json::{self, Fail, Value};
use crate::manifest_native::{self, NativeKeys};
pub use crate::manifest_native::{Allocator, PanicMode, Threading};
pub use crate::manifest_schedules::{Discovery, Schedule};
use crate::version::{VersionError, abi_accepted_against, pack_abi};

/// The plugin API this host speaks, `(major, minor)`.
pub const PLUGIN_API: (u16, u16) = (1, 0);

const MAX_POINTS: usize = 16;
const MAX_CAPABILITIES: usize = 16;
const EVENTS: &[&str] = &[
    "node.started",
    "node.stopping",
    "index.created",
    "index.deleted",
    "meta.changed",
];

/// Why a manifest was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// Built for a plugin API this host does not accept; judged before any
    /// other key, so a newer manifest is refused for that.
    Api(VersionError),
    /// A key is at fault.
    Invalid(DescriptorError),
}

impl From<DescriptorError> for ManifestError {
    fn from(e: DescriptorError) -> Self {
        Self::Invalid(e)
    }
}

/// A point a plugin serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestPoint {
    pub(crate) name: String,
    version: u32,
}

impl ManifestPoint {
    /// The point's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The point's version.
    pub fn version(&self) -> u32 {
        self.version
    }
}

/// A REST route a plugin declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) action: String,
    pub(crate) query: Vec<String>,
    pub(crate) max_in: Option<u32>,
    pub(crate) max_out: Option<u32>,
}

impl Route {
    /// The HTTP method.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The path, with `{name}` segments.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The action name the route asks to be authorised as.
    pub fn action(&self) -> &str {
        &self.action
    }

    /// The query parameters the route takes, besides its path's.
    pub fn query(&self) -> &[String] {
        &self.query
    }

    /// The most request-body bytes the route declares, when it declares one;
    /// otherwise the `rest` point's ceiling applies.
    pub fn max_in(&self) -> Option<u32> {
        self.max_in
    }

    /// The most response-body bytes the route declares, when it declares one;
    /// otherwise the `rest` point's ceiling applies.
    pub fn max_out(&self) -> Option<u32> {
        self.max_out
    }
}

/// A plugin's manifest, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    id: String,
    version: (u32, u32, u32),
    api: (u16, u16),
    points: Vec<ManifestPoint>,
    routes: Vec<Route>,
    events: Vec<String>,
    topics: Vec<String>,
    schedules: Vec<Schedule>,
    capabilities: Vec<Capability>,
    budget: Budget,
    limits: Limits,
    native: NativeKeys,
}

impl Manifest {
    /// Parses and validates `bytes`. The plugin API version is judged first.
    ///
    /// # Errors
    ///
    /// [`ManifestError::Api`] for a version this host does not accept, else
    /// [`ManifestError::Invalid`] naming the first key at fault, or none for
    /// a document that is too large, not UTF-8 or not JSON.
    pub fn parse(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_DESCRIPTOR_BYTES as usize {
            return Err(DescriptorError::at("", "larger than the manifest ceiling").into());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| DescriptorError::at("", "not UTF-8"))?;
        let root = match json::parse(text) {
            Ok(v) => v,
            Err(Fail::Duplicate(k)) => return Err(DescriptorError::at(&k, "repeated").into()),
            Err(Fail::Syntax) => return Err(DescriptorError::at("", "not JSON").into()),
        };
        let Value::Obj(items) = root else {
            return Err(DescriptorError::at("", "not an object").into());
        };
        Self::from_items(items)
    }

    /// Judges the plugin API first, then every key.
    pub(crate) fn from_items(items: Vec<(String, Value)>) -> Result<Self, ManifestError> {
        if let Some((major, minor)) = declared_api(&items) {
            abi_accepted_against(PLUGIN_API.0, PLUGIN_API.1, pack_abi(major, minor))
                .map_err(ManifestError::Api)?;
        }
        Self::read(items).map_err(Into::into)
    }

    fn read(items: Vec<(String, Value)>) -> Result<Self, DescriptorError> {
        let top = Members::new(
            "",
            items,
            &[
                "plugin",
                "points",
                "routes",
                "events",
                "topics",
                "schedules",
                "capabilities",
                "budget",
                "limits",
            ],
        )?;
        let head = object(
            &top,
            "plugin",
            &["id", "version", "api", "threading", "panic", "allocator"],
        )?;
        let native = manifest_native::read(&head)?;
        let id = id(&head.string("id")?)?;
        let version = triple(&head.string("version")?, "plugin.version")?;
        let api = pair(&head.string("api")?, "plugin.api")?;
        let points = points(&top)?;
        let routes = crate::manifest_routes::routes(&top, &points)?;
        let events = events(&top, &points)?;
        let topics = crate::manifest_topics::topics(&top, &points, &events)?;
        let capabilities = capabilities(&top)?;
        let schedules = crate::manifest_schedules::schedules(&top, &points, &capabilities)?;
        Ok(Self {
            id,
            version,
            api,
            points,
            routes,
            events,
            topics,
            schedules,
            capabilities,
            budget: budget(&top)?,
            limits: limits(&top)?,
            native,
        })
    }

    /// Whether this manifest may run on `tier`: every point is one the
    /// catalogue lets that tier serve, a pure point holds no capability, and
    /// an out-of-process plugin holds only what a process can be given.
    ///
    /// # Errors
    ///
    /// [`DescriptorError`] naming the first point or capability at fault.
    pub fn for_tier(&self, tier: Tier) -> Result<(), DescriptorError> {
        for (i, p) in self.points.iter().enumerate() {
            let spec = point(&p.name).ok_or_else(|| {
                DescriptorError::at(&format!("points[{i}].name"), "not in the catalogue")
            })?;
            if !spec.served_on(tier) {
                return Err(DescriptorError::at(
                    &format!("points[{i}].name"),
                    match tier {
                        Tier::Native => "not served on the native tier",
                        Tier::Wasm => "not served on the wasm tier",
                        Tier::Grpc => "not served on the grpc tier",
                    },
                ));
            }
            if spec.determinism == Determinism::Pure && !self.capabilities.is_empty() {
                return Err(DescriptorError::at(
                    "capabilities",
                    "a pure point takes no capability",
                ));
            }
        }
        for (i, c) in self.capabilities.iter().enumerate() {
            if !c.allowed_on(tier) {
                return Err(DescriptorError::at(
                    &format!("capabilities[{i}]"),
                    "not given to this tier",
                ));
            }
        }
        Ok(())
    }

    /// The plugin's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The plugin's own version.
    pub fn version(&self) -> (u32, u32, u32) {
        self.version
    }

    /// The plugin API `(major, minor)` it was built against.
    pub fn api(&self) -> (u16, u16) {
        self.api
    }

    /// The points it serves.
    pub fn points(&self) -> &[ManifestPoint] {
        &self.points
    }

    /// The routes it declares.
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// The events it subscribes to.
    pub fn events(&self) -> &[String] {
        &self.events
    }

    /// The change-hint topics the host registers for it at load.
    pub fn topics(&self) -> &[String] {
        &self.topics
    }

    /// The kinds of scheduled job it declares.
    pub fn schedules(&self) -> &[Schedule] {
        &self.schedules
    }

    /// The capabilities it asks for.
    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    /// The most each call may do.
    pub fn budget(&self) -> Budget {
        self.budget
    }

    /// What it asks to lower.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Whether this manifest may run as a dynamic library: it may run on the
    /// native tier, states `threading`, and does not abort on a panic.
    ///
    /// # Errors
    ///
    /// [`DescriptorError`] naming the first key at fault.
    pub fn for_dynamic_library(&self) -> Result<(), DescriptorError> {
        self.for_tier(Tier::Native)?;
        manifest_native::judge(&self.native)
    }

    /// Whether calls to a native library may overlap, when it said.
    pub fn threading(&self) -> Option<Threading> {
        self.native.threading
    }

    /// What a panic in a native library does.
    pub fn panic_mode(&self) -> PanicMode {
        self.native.panic
    }

    /// Whose allocator a native library's heap comes from.
    pub fn allocator(&self) -> Allocator {
        self.native.allocator
    }
}

/// The `plugin.api` a manifest declares, when it declares one this reads.
fn declared_api(items: &[(String, Value)]) -> Option<(u16, u16)> {
    let Value::Obj(head) = &items.iter().find(|(k, _)| k == "plugin")?.1 else {
        return None;
    };
    let Value::Str(api) = &head.iter().find(|(k, _)| k == "api")?.1 else {
        return None;
    };
    pair(api, "plugin.api").ok()
}

/// The members of the object at `key`, which must be there.
fn object(top: &Members, key: &str, allowed: &[&str]) -> Result<Members, DescriptorError> {
    let Value::Obj(items) = top.require(key)? else {
        return Err(DescriptorError::at(key, "not an object"));
    };
    // ALLOC: one manifest, at most a handful of members.
    Members::new(key, items.clone(), allowed)
}

/// An id of 2 to 41 characters: lowercase to start, then lowercase, digits, `_` and `-`.
fn id(text: &str) -> Result<String, DescriptorError> {
    let mut chars = text.chars();
    let ok = (2..=41).contains(&text.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if ok {
        // ALLOC: one manifest, at most 41 bytes.
        Ok(text.to_owned())
    } else {
        Err(DescriptorError::at("plugin.id", "not a valid plugin id"))
    }
}

pub(crate) fn array<'a>(
    top: &'a Members,
    key: &str,
) -> Result<Option<&'a [Value]>, DescriptorError> {
    match top.get(key) {
        None => Ok(None),
        Some(Value::Arr(items)) => Ok(Some(items)),
        Some(_) => Err(DescriptorError::at(key, "not an array")),
    }
}

fn points(top: &Members) -> Result<Vec<ManifestPoint>, DescriptorError> {
    let Value::Arr(items) = top.require("points")? else {
        return Err(DescriptorError::at("points", "not an array"));
    };
    if items.is_empty() || items.len() > MAX_POINTS {
        return Err(DescriptorError::at("points", "needs 1 to 16 points"));
    }
    // ALLOC: one manifest, at most MAX_POINTS entries.
    let mut out: Vec<ManifestPoint> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        // ALLOC: one manifest, a short key per point.
        let at = format!("points[{i}]");
        let Value::Obj(fields) = item else {
            return Err(DescriptorError::at(&at, "not an object"));
        };
        // ALLOC: one manifest, two members.
        let one = Members::new(&at, fields.clone(), &["name", "version"])?;
        let name = one.string("name")?;
        let key = path(&at, "name");
        let spec = point(&name).ok_or_else(|| DescriptorError::at(&key, "not in the catalogue"))?;
        if out.iter().any(|p| p.name == name) {
            return Err(DescriptorError::at(&key, "repeated"));
        }
        let version = one.int("version", 0, u64::from(u32::MAX))?;
        if version != u64::from(spec.version) {
            return Err(DescriptorError::at(
                &path(&at, "version"),
                "not the version this host serves",
            ));
        }
        out.push(ManifestPoint {
            name,
            version: spec.version,
        });
    }
    Ok(out)
}

pub(crate) fn serves(points: &[ManifestPoint], name: &str) -> bool {
    points.iter().any(|p| p.name == name)
}

fn events(top: &Members, points: &[ManifestPoint]) -> Result<Vec<String>, DescriptorError> {
    let Some(items) = array(top, "events")? else {
        return Ok(Vec::new());
    };
    if !serves(points, "lifecycle") {
        return Err(DescriptorError::at("events", "needs the lifecycle point"));
    }
    // ALLOC: one manifest, at most one entry per known event.
    let mut out: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("events[{i}]");
        match item {
            Value::Str(s) if EVENTS.contains(&s.as_str()) && !out.contains(s) => {
                out.push(s.clone());
            }
            _ => return Err(DescriptorError::at(&at, "not a known event, or repeated")),
        }
    }
    Ok(out)
}

fn capabilities(top: &Members) -> Result<Vec<Capability>, DescriptorError> {
    let Some(items) = array(top, "capabilities")? else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_CAPABILITIES {
        return Err(DescriptorError::at(
            "capabilities",
            "more than 16 capabilities",
        ));
    }
    // ALLOC: one manifest, at most MAX_CAPABILITIES entries.
    let mut out: Vec<Capability> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("capabilities[{i}]");
        let cap = match item {
            Value::Str(s) => Capability::parse(s),
            _ => None,
        };
        match cap {
            Some(c) if !out.contains(&c) => out.push(c),
            _ => {
                return Err(DescriptorError::at(
                    &at,
                    "not a known capability, or repeated",
                ));
            }
        }
    }
    Ok(out)
}

fn budget(top: &Members) -> Result<Budget, DescriptorError> {
    let Some(value) = top.get("budget") else {
        return Ok(Budget::default());
    };
    let Value::Obj(items) = value else {
        return Err(DescriptorError::at("budget", "not an object"));
    };
    // ALLOC: one manifest, at most four members.
    let inner = Members::new(
        "budget",
        items.clone(),
        &["state_ops", "searches", "egress", "index_ops"],
    )?;
    let one = |key: &str| -> Result<u32, DescriptorError> {
        if inner.get(key).is_none() {
            return Ok(0);
        }
        let n = inner.int(key, 0, MAX_BUDGET)?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    };
    Ok(Budget {
        state_ops: one("state_ops")?,
        searches: one("searches")?,
        egress: one("egress")?,
        index_ops: one("index_ops")?,
    })
}
