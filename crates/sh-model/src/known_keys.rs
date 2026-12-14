//! The keys this build knows in each committed file, for the lenient read
//! of the format-version policy (KTD1, see [`crate::toml_io`]).
//!
//! A [`Shape`] mirrors the serde types of one file. [`prune`] walks a parsed
//! document against it, removes every key the shape does not list and
//! returns their paths, so the document can then be deserialized by the
//! normal (`deny_unknown_fields`) types. Only keys are checked here; values
//! are left to the deserializer, so a wrong type or a bad value is still an
//! error.
//!
//! A feature that adds a key adds it to its serde type and to the shape
//! here. The `every_key_the_build_writes_is_known` test in
//! `tests/serialize_roundtrip.rs` fails when the two drift apart.

/// The known keys of one value.
pub(crate) enum Shape {
    /// A value whose content is not checked here (a scalar or an enum).
    Value,
    /// An object with a fixed set of keys (a struct).
    Fields(&'static [(&'static str, Shape)]),
    /// An object keyed by names (tables, areas, ...), every value of the
    /// inner shape.
    Map(&'static Shape),
    /// An array whose items have the inner shape.
    List(&'static Shape),
}

use Shape::{Fields, List, Map, Value};

const QUALIFIED_NAME: Shape = Fields(&[("schema", Value), ("name", Value)]);

/// `schemahouse.toml` (see `RawDoc` in [`crate::toml_io`]).
pub(crate) const DIAGRAM: Shape = Fields(&[
    ("format_version", Value),
    (
        "source",
        Fields(&[
            ("adapter", Value),
            ("dialect", Value),
            ("image", Value),
            ("ddl", Value),
            ("dbml", Value),
        ]),
    ),
    (
        "lint",
        Fields(&[("rules", Map(&Fields(&[("enabled", Value)])))]),
    ),
    ("schemas", Map(&Fields(&[("hidden", Value)]))),
    (
        "tables",
        Map(&Map(&Fields(&[
            ("x", Value),
            ("y", Value),
            ("collapsed", Value),
            ("color", Value),
            ("hidden", Value),
            ("area", Value),
            ("note", Value),
            (
                "suppress",
                List(&Fields(&[
                    ("rule", Value),
                    ("columns", Value),
                    ("index", Value),
                    ("reason", Value),
                ])),
            ),
        ]))),
    ),
    (
        "areas",
        Map(&Fields(&[
            ("x", Value),
            ("y", Value),
            ("w", Value),
            ("h", Value),
            ("label", Value),
            ("color", Value),
        ])),
    ),
    (
        "notes",
        Map(&Fields(&[
            ("x", Value),
            ("y", Value),
            ("w", Value),
            ("h", Value),
            ("color", Value),
            ("tables", List(&QUALIFIED_NAME)),
            ("text", Value),
        ])),
    ),
    (
        "viewpoints",
        Map(&Fields(&[
            ("name", Value),
            ("viewpoint", Value),
            (
                "tables",
                Map(&Map(&Fields(&[
                    ("x", Value),
                    ("y", Value),
                    ("member", Value),
                ]))),
            ),
        ])),
    ),
]);

const COLUMN: Shape = Fields(&[
    ("name", Value),
    ("data_type", Value),
    ("nullable", Value),
    ("default", Value),
    ("identity", Value),
    ("generated", Value),
    ("comment", Value),
]);

const NAMED_COLUMNS: Shape = Fields(&[("name", Value), ("columns", Value)]);

const FOREIGN_KEY: Shape = Fields(&[
    ("name", Value),
    ("columns", Value),
    ("referenced_table", QUALIFIED_NAME),
    ("referenced_columns", Value),
    ("on_delete", Value),
    ("on_update", Value),
]);

const TABLE: Shape = Fields(&[
    ("name", QUALIFIED_NAME),
    ("kind", Value),
    ("comment", Value),
    ("columns", List(&COLUMN)),
    ("primary_key", NAMED_COLUMNS),
    ("foreign_keys", List(&FOREIGN_KEY)),
    ("unique_constraints", List(&NAMED_COLUMNS)),
    (
        "check_constraints",
        List(&Fields(&[("name", Value), ("expression", Value)])),
    ),
    (
        "indexes",
        List(&Fields(&[
            ("name", Value),
            ("columns", Value),
            ("unique", Value),
            ("method", Value),
            ("predicate", Value),
        ])),
    ),
    ("view_definition", Value),
]);

/// `schemahouse.snapshot.json` (see [`crate::Snapshot`] and
/// [`crate::SchemaModel`]).
pub(crate) const SNAPSHOT: Shape = Fields(&[
    ("format_version", Value),
    (
        "provenance",
        Fields(&[
            ("executed", Value),
            ("source", Value),
            ("dialect", Value),
            ("image_digest", Value),
            ("introspector_version", Value),
            ("context_fingerprint", Value),
        ]),
    ),
    (
        "built_from",
        List(&Fields(&[("unit_id", Value), ("fingerprint", Value)])),
    ),
    (
        "schema",
        Fields(&[
            ("schemas", Value),
            ("tables", List(&TABLE)),
            (
                "enums",
                List(&Fields(&[("name", QUALIFIED_NAME), ("values", Value)])),
            ),
            (
                "composites",
                List(&Fields(&[
                    ("name", QUALIFIED_NAME),
                    (
                        "fields",
                        List(&Fields(&[("name", Value), ("data_type", Value)])),
                    ),
                ])),
            ),
            (
                "unrepresented",
                List(&Fields(&[
                    ("kind", Value),
                    ("schema", Value),
                    ("name", Value),
                    ("table", QUALIFIED_NAME),
                    ("detail", Value),
                ])),
            ),
        ]),
    ),
]);

/// A parsed document tree (`toml::Value` or `serde_json::Value`).
pub(crate) trait Node: Sized {
    /// The keys of an object, `None` for any other value.
    fn keys(&self) -> Option<Vec<String>>;
    fn child_mut(&mut self, key: &str) -> Option<&mut Self>;
    fn remove(&mut self, key: &str);
    /// The items of an array, `None` for any other value.
    fn items_mut(&mut self) -> Option<&mut Vec<Self>>;
}

impl Node for toml::Value {
    fn keys(&self) -> Option<Vec<String>> {
        Some(self.as_table()?.keys().cloned().collect())
    }
    fn child_mut(&mut self, key: &str) -> Option<&mut Self> {
        self.as_table_mut()?.get_mut(key)
    }
    fn remove(&mut self, key: &str) {
        if let Some(t) = self.as_table_mut() {
            t.remove(key);
        }
    }
    fn items_mut(&mut self) -> Option<&mut Vec<Self>> {
        self.as_array_mut()
    }
}

impl Node for serde_json::Value {
    fn keys(&self) -> Option<Vec<String>> {
        Some(self.as_object()?.keys().cloned().collect())
    }
    fn child_mut(&mut self, key: &str) -> Option<&mut Self> {
        self.as_object_mut()?.get_mut(key)
    }
    fn remove(&mut self, key: &str) {
        if let Some(o) = self.as_object_mut() {
            o.remove(key);
        }
    }
    fn items_mut(&mut self) -> Option<&mut Vec<Self>> {
        self.as_array_mut()
    }
}

/// Removes every key of `node` that `shape` does not know and returns their
/// paths in walk order, in TOML dotted-key style (`tables."public"."a".shade`,
/// `notes."n1".tables[0].role`). Recursion follows the shape, so its depth
/// is bounded by the shape, never by the input.
pub(crate) fn prune<N: Node>(shape: &Shape, node: &mut N) -> Vec<String> {
    let mut out = Vec::new();
    walk(shape, node, "", &mut out);
    out
}

fn walk<N: Node>(shape: &Shape, node: &mut N, path: &str, out: &mut Vec<String>) {
    match shape {
        Value => {}
        Fields(fields) => {
            let Some(keys) = node.keys() else { return };
            for key in keys {
                let here = join(path, &field_segment(&key));
                match fields.iter().find(|(name, _)| *name == key) {
                    Some((_, inner)) => {
                        if let Some(child) = node.child_mut(&key) {
                            walk(inner, child, &here, out);
                        }
                    }
                    None => {
                        node.remove(&key);
                        out.push(here);
                    }
                }
            }
        }
        Map(inner) => {
            let Some(keys) = node.keys() else { return };
            for key in keys {
                let here = join(path, &quoted(&key));
                if let Some(child) = node.child_mut(&key) {
                    walk(inner, child, &here, out);
                }
            }
        }
        List(inner) => {
            let Some(items) = node.items_mut() else {
                return;
            };
            for (i, item) in items.iter_mut().enumerate() {
                walk(inner, item, &format!("{path}[{i}]"), out);
            }
        }
    }
}

fn join(path: &str, segment: &str) -> String {
    if path.is_empty() {
        segment.to_string()
    } else {
        format!("{path}.{segment}")
    }
}

/// A struct key as written: bare when TOML allows it, quoted otherwise.
fn field_segment(key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare {
        crate::limits::short(key)
    } else {
        quoted(key)
    }
}

/// A name key, always quoted (as `schemahouse.toml` writes it), shortened
/// so a hostile key can't make a notice huge.
fn quoted(key: &str) -> String {
    // A &str always serializes to a JSON string, which is also a valid TOML
    // basic string.
    serde_json::to_string(&crate::limits::short(key)).unwrap_or_else(|_| "\"\"".into())
}
