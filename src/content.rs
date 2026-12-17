//! Shared content package manifests, dependency resolution, and lockfile hashes (spec 15).

use crate::error::{ErrorCode, NexusError, Result};
use crate::id::QualifiedId;
use crate::json;
use crate::message::{req_str};
use crate::text::Text;
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Metadata, definition hashes, engine sections, and capability requirements for a shared content package (NEXUS §15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentManifest {
    pub pack_id: String,
    pub version: String,
    pub schema_versions: BTreeMap<String, i64>,
    /// Pinned dependencies: pack_id -> required version.
    pub dependencies: BTreeMap<String, String>,
    pub content_hash: String,
    pub required_capabilities: BTreeSet<String>,
    pub extensions: Vec<String>,
    /// Definition paths mapped to their canonical content hashes (NEXUS §15).
    pub definitions: BTreeMap<String, String>,
    /// Per-engine sections declared by this package (NEXUS §15).
    pub engine_sections: BTreeMap<Text, Value>,
}

impl ContentManifest {
    pub fn new(pack_id: &str, version: &str, content_hash: &str) -> Result<Self> {
        QualifiedId::parse(pack_id)?;
        if version.is_empty() || content_hash.is_empty() {
            return Err(NexusError::new(ErrorCode::InvalidSchema, "version and content_hash must not be empty"));
        }
        Ok(ContentManifest {
            pack_id: pack_id.into(),
            version: version.into(),
            schema_versions: BTreeMap::new(),
            dependencies: BTreeMap::new(),
            content_hash: content_hash.into(),
            required_capabilities: BTreeSet::new(),
            extensions: Vec::new(),
            definitions: BTreeMap::new(),
            engine_sections: BTreeMap::new(),
        })
    }

    /// Registers a definition path and its canonical hash in this manifest (NEXUS §15).
    pub fn add_definition(&mut self, path: impl Into<String>, value: &Value) {
        self.definitions.insert(path.into(), json::hash(value));
    }

    /// Registers an engine section in this manifest (NEXUS §15).
    pub fn add_engine_section(&mut self, section: impl Into<String>, data: Value) {
        self.engine_sections.insert(section.into().into(), data);
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("pack_id", self.pack_id.as_str().into()),
            ("version", self.version.as_str().into()),
            ("schema_versions", Value::Map(self.schema_versions.iter().map(|(k, v)| (k.into(), Value::Int(*v))).collect())),
            ("dependencies", Value::Map(self.dependencies.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect())),
            ("content_hash", self.content_hash.as_str().into()),
            ("required_capabilities", Value::List(self.required_capabilities.iter().map(|s| s.as_str().into()).collect())),
            ("extensions", Value::List(self.extensions.iter().map(|s| s.as_str().into()).collect())),
            ("definitions", Value::Map(self.definitions.iter().map(|(k, v)| (k.into(), v.as_str().into())).collect())),
            ("engine_sections", Value::Map(self.engine_sections.clone().into())),
        ])
    }

    pub fn from_value(v: &Value) -> Result<Self> {
        let mut m = Self::new(&req_str(v, "pack_id")?, &req_str(v, "version")?, &req_str(v, "content_hash")?)?;
        if let Some(Value::Map(sv)) = v.get("schema_versions") {
            for (k, val) in sv {
                let n = val.as_int().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "schema_version must be int"))?;
                m.schema_versions.insert(k.to_string(), n);
            }
        }
        if let Some(Value::Map(deps)) = v.get("dependencies") {
            for (k, val) in deps {
                let s = val.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "dependency version must be string"))?;
                m.dependencies.insert(k.to_string(), s.to_string());
            }
        }
        if let Some(Value::List(caps)) = v.get("required_capabilities") {
            for c in caps {
                let s = c.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "capability must be string"))?;
                m.required_capabilities.insert(s.to_string());
            }
        }
        if let Some(Value::List(exts)) = v.get("extensions") {
            for e in exts {
                let s = e.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "extension must be string"))?;
                m.extensions.push(s.to_string());
            }
        }
        if let Some(defs) = v.get("definitions") {
            let map = defs.as_map().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "definitions must be a map"))?;
            for (path, hash) in map {
                let h = hash.as_str().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "definition hash must be string"))?;
                if path.is_empty() || h.is_empty() {
                    return Err(NexusError::new(ErrorCode::InvalidSchema, "definition path and hash must not be empty"));
                }
                m.definitions.insert(path.to_string(), h.to_string());
            }
        }
        if let Some(sections) = v.get("engine_sections") {
            let map = sections.as_map().ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "engine_sections must be a map"))?;
            for (k, val) in map {
                if k.is_empty() {
                    return Err(NexusError::new(ErrorCode::InvalidSchema, "engine section key must not be empty"));
                }
                m.engine_sections.insert(k.clone(), val.clone());
            }
        }
        Ok(m)
    }
}

/// Resolves and validates a set of content packages into a deterministic dependency order and lockfile hash.
#[derive(Clone, Debug, Default)]
pub struct ContentRegistry {
    packs: BTreeMap<String, ContentManifest>,
}

impl ContentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a content manifest; rejects duplicate pack IDs.
    pub fn add(&mut self, manifest: ContentManifest) -> Result<()> {
        if self.packs.contains_key(&manifest.pack_id) {
            return Err(NexusError::new(
                ErrorCode::DuplicateConflict,
                format!("content pack {} already registered", manifest.pack_id),
            ));
        }
        self.packs.insert(manifest.pack_id.clone(), manifest);
        Ok(())
    }

    /// Resolves the dependency graph in canonical topological order.
    /// Rejects missing dependencies, version mismatches, and dependency cycles.
    pub fn resolve(&self) -> Result<Vec<&ContentManifest>> {
        for (id, m) in &self.packs {
            for (dep, req_ver) in &m.dependencies {
                let target = self.packs.get(dep).ok_or_else(|| {
                    NexusError::new(ErrorCode::UnknownReference, format!("pack {id} depends on missing pack {dep}"))
                })?;
                if &target.version != req_ver {
                    return Err(NexusError::new(
                        ErrorCode::IncompatibleVersion,
                        format!("pack {id} requires {dep}@{req_ver}, found {}", target.version),
                    ));
                }
            }
        }
        let mut done: BTreeSet<String> = BTreeSet::new();
        let mut order: Vec<&ContentManifest> = Vec::new();
        while done.len() < self.packs.len() {
            let mut ready: Vec<&ContentManifest> = self
                .packs
                .values()
                .filter(|m| !done.contains(&m.pack_id) && m.dependencies.keys().all(|d| done.contains(d)))
                .collect();
            if ready.is_empty() {
                let stuck: Vec<&str> = self.packs.keys().filter(|k| !done.contains(*k)).map(String::as_str).collect();
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("content dependency cycle among {}", stuck.join(", ")),
                ));
            }
            ready.sort_by(|a, b| a.pack_id.cmp(&b.pack_id));
            let next = ready[0];
            done.insert(next.pack_id.clone());
            order.push(next);
        }
        Ok(order)
    }

    /// Validates that every definition path declared in `pack_id`'s manifest is present in `definitions` and
    /// matches its pinned canonical hash (NEXUS §15). Refuses missing definitions with [`ErrorCode::UnknownReference`]
    /// and hash mismatches with [`ErrorCode::InvalidSchema`].
    pub fn validate_definitions(&self, pack_id: &str, definitions: &BTreeMap<Text, Value>) -> Result<()> {
        let manifest = self
            .packs
            .get(pack_id)
            .ok_or_else(|| NexusError::new(ErrorCode::UnknownReference, format!("unknown content pack {pack_id}")))?;
        for (path, expected_hash) in &manifest.definitions {
            let def = definitions.get(path.as_str()).ok_or_else(|| {
                NexusError::new(
                    ErrorCode::UnknownReference,
                    format!("pack {pack_id} requires definition {path}, which was not provided"),
                )
            })?;
            let actual_hash = json::hash(def);
            if &actual_hash != expected_hash {
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("definition hash mismatch for {pack_id} ({path}): expected {expected_hash}, got {actual_hash}"),
                ));
            }
        }
        Ok(())
    }

    /// Canonical lockfile hash over all resolved packages.
    pub fn lockfile_hash(&self) -> Result<String> {
        let resolved = self.resolve()?;
        let v = Value::List(resolved.into_iter().map(ContentManifest::to_value).collect());
        Ok(json::hash(&v))
    }
}

/// The format name of the bundle a host loads: one data document holding the packages of the slots (the world's,
/// the agency's, the narrative's), the symbol file and the graphs to start (NEXUS §15; SCRIBE §15): data that a
/// GDScript function could read (AGENTS.md rule 1). It was `blackaxiom-link`'s; it is the protocol's.
pub const BUNDLE_FORMAT: &str = "blackaxiom.bundle";

/// The hash a bundle carries under `hash` and a save records: the bundle without that field.
pub fn bundle_hash(bundle: &Value) -> String {
    match bundle {
        Value::Map(m) => json::hash(&Value::Map(m.iter().filter(|(k, _)| k.as_str() != "hash").map(|(k, v)| (k.clone(), v.clone())).collect())),
        other => json::hash(other),
    }
}
