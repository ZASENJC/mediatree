//! A JSON Schema validator for the keyword subset `contracts/*.schema.json` uses.
//!
//! # Why this exists instead of the `jsonschema` crate
//!
//! ADR-004 bans `fancy-regex` outright, and `rust/deny.toml` turns that ban into a
//! build failure. The `jsonschema` crate (0.26 and every version in the offline
//! registry) declares `fancy-regex` as a **non-optional** dependency, so using it
//! would put a banned crate into the workspace graph — `cargo deny check` is part
//! of the definition of done, so that is not a trade-off this card may make.
//!
//! The schemas under `contracts/` are small and use a fixed keyword set. Supporting
//! exactly that set here gives a real validation check with `regex` (the crate
//! ADR-004 names as the replacement) and `serde_json`, and it keeps the dependency
//! footprint of a contract crate honest.
//!
//! # Supported keywords
//!
//! `type`, `properties`, `required`, `additionalProperties`, `propertyNames`,
//! `items`, `minItems`, `uniqueItems`, `minLength`, `pattern`, `minimum`,
//! `maximum`, `enum`, `const`, `allOf`, `anyOf`, `oneOf`, `if`/`then`, `$ref`
//! (local `#/$defs/...` and `#/definitions/...` only), `$defs`, `definitions`,
//! `$schema`, `$id`, `title`, `description`, `$comment`, `format` (ignored, as
//! draft 2020-12 says it is an annotation by default).
//!
//! Anything outside that set is reported as **unsupported** rather than silently
//! ignored: a schema that grew a keyword this validator does not implement would
//! otherwise appear to pass while checking nothing.
//!
//! This module is `#[path]`-included by the test binaries that need it; it is not
//! part of the published crate.

use std::collections::BTreeSet;

use regex::Regex;
use serde_json::{Map, Value};

/// One validation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    /// JSON-pointer-ish path to the offending instance value.
    pub path: String,
    /// Why it failed.
    pub message: String,
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(formatter, "{}", self.message)
        } else {
            write!(formatter, "{}: {}", self.path, self.message)
        }
    }
}

/// A compiled schema document.
#[derive(Debug)]
pub struct Validator {
    root: Value,
}

/// Keywords this validator implements. Everything else is an error, so a schema
/// cannot quietly grow semantics that are not checked.
const SUPPORTED: &[&str] = &[
    "$schema",
    "$id",
    "$comment",
    "$ref",
    "$defs",
    "definitions",
    "title",
    "description",
    "format",
    "type",
    "properties",
    "required",
    "additionalProperties",
    "propertyNames",
    "items",
    "minItems",
    "uniqueItems",
    "minLength",
    "pattern",
    "minimum",
    "maximum",
    "enum",
    "const",
    "allOf",
    "anyOf",
    "oneOf",
    "if",
    "then",
];

impl Validator {
    /// Compiles `schema`.
    ///
    /// # Errors
    ///
    /// Returns a message when the document is not an object, uses an unsupported
    /// keyword, or contains an unresolvable `$ref`.
    pub fn compile(schema: Value) -> Result<Self, String> {
        if !schema.is_object() {
            return Err("the schema root must be an object".to_string());
        }
        let validator = Validator { root: schema };
        validator.audit_keywords(&validator.root.clone())?;
        validator.audit_refs(&validator.root.clone())?;
        Ok(validator)
    }

    /// Validates `instance`, returning every failure.
    #[must_use]
    pub fn errors(&self, instance: &Value) -> Vec<SchemaError> {
        let mut errors = Vec::new();
        self.validate(&self.root, instance, "", &mut errors);
        errors
    }

    // -- audit ------------------------------------------------------------- #
    fn audit_keywords(&self, schema: &Value) -> Result<(), String> {
        let Some(object) = schema.as_object() else {
            return Ok(());
        };
        for (keyword, value) in object {
            if !SUPPORTED.contains(&keyword.as_str()) {
                return Err(format!(
                    "unsupported JSON Schema keyword `{keyword}`; this validator implements {SUPPORTED:?}"
                ));
            }
            match keyword.as_str() {
                "properties" | "$defs" | "definitions" => {
                    for (_, child) in value.as_object().into_iter().flatten() {
                        self.audit_keywords(child)?;
                    }
                }
                "additionalProperties" | "propertyNames" | "items" | "if" | "then" => {
                    self.audit_keywords(value)?;
                }
                "allOf" | "anyOf" | "oneOf" => {
                    for child in value.as_array().into_iter().flatten() {
                        self.audit_keywords(child)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn audit_refs(&self, schema: &Value) -> Result<(), String> {
        let Some(object) = schema.as_object() else {
            return Ok(());
        };
        for (keyword, value) in object {
            match keyword.as_str() {
                "$ref" => {
                    let pointer = value
                        .as_str()
                        .ok_or_else(|| "`$ref` must be a string".to_string())?;
                    self.resolve(pointer)?;
                }
                "properties" | "$defs" | "definitions" => {
                    for (_, child) in value.as_object().into_iter().flatten() {
                        self.audit_refs(child)?;
                    }
                }
                "additionalProperties" | "propertyNames" | "items" | "if" | "then" => {
                    self.audit_refs(value)?;
                }
                "allOf" | "anyOf" | "oneOf" => {
                    for child in value.as_array().into_iter().flatten() {
                        self.audit_refs(child)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn resolve(&self, pointer: &str) -> Result<&Value, String> {
        let Some(rest) = pointer.strip_prefix("#/") else {
            return Err(format!(
                "only local `#/...` references are supported, got `{pointer}`"
            ));
        };
        let mut current = &self.root;
        for segment in rest.split('/') {
            let segment = segment.replace("~1", "/").replace("~0", "~");
            current = current
                .get(&segment)
                .ok_or_else(|| format!("`$ref` `{pointer}` does not resolve"))?;
        }
        Ok(current)
    }

    // -- validation -------------------------------------------------------- #
    fn validate(
        &self,
        schema: &Value,
        instance: &Value,
        path: &str,
        errors: &mut Vec<SchemaError>,
    ) {
        let Some(object) = schema.as_object() else {
            return;
        };

        if let Some(pointer) = object.get("$ref").and_then(Value::as_str) {
            // `$ref` wins over sibling keywords in draft 2020-12 for our schemas
            // (none mix `$ref` with siblings), so validating the target is
            // sufficient.
            if let Ok(target) = self.resolve(pointer) {
                let target = target.clone();
                self.validate(&target, instance, path, errors);
            }
            return;
        }

        // `type` is a string in almost every schema and an array of strings when a
        // field may hold more than one type (`"type": ["string", "null"]`). Both
        // forms are legal draft 2020-12, and handling only the array form would
        // silently accept everything, so both are checked here.
        let types: Vec<&str> = match object.get("type") {
            Some(Value::String(single)) => vec![single.as_str()],
            Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !types.is_empty() {
            let actual = type_name(instance);
            if !types.contains(&actual) {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("expected type {types:?}, got `{actual}`"),
                });
                // A wrong type makes every other keyword meaningless.
                return;
            }
        }

        if let Some(expected) = object.get("const") {
            if instance != expected {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("expected const {expected}, got {instance}"),
                });
            }
        }

        if let Some(Value::Array(allowed)) = object.get("enum") {
            if !allowed.contains(instance) {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!(
                        "`{instance}` is not one of the {len} allowed values",
                        len = allowed.len()
                    ),
                });
            }
        }

        if let Some(minimum) = object.get("minimum").and_then(Value::as_f64) {
            if let Some(number) = instance.as_f64() {
                if number < minimum {
                    errors.push(SchemaError {
                        path: path.to_string(),
                        message: format!("{number} is below the minimum {minimum}"),
                    });
                }
            }
        }

        if let Some(maximum) = object.get("maximum").and_then(Value::as_f64) {
            if let Some(number) = instance.as_f64() {
                if number > maximum {
                    errors.push(SchemaError {
                        path: path.to_string(),
                        message: format!("{number} is above the maximum {maximum}"),
                    });
                }
            }
        }

        if let Some(text) = instance.as_str() {
            self.validate_string(object, text, path, errors);
        }

        if let Some(array) = instance.as_array() {
            self.validate_array(object, array, path, errors);
        }

        if let Some(map) = instance.as_object() {
            self.validate_object(object, map, path, errors);
        }

        if let Some(Value::Array(branches)) = object.get("allOf") {
            for branch in branches {
                self.validate(branch, instance, path, errors);
            }
        }

        if let Some(Value::Array(branches)) = object.get("anyOf") {
            let matched = branches
                .iter()
                .any(|branch| self.branch_valid(branch, instance));
            if !matched {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: "no `anyOf` branch matched".to_string(),
                });
            }
        }

        if let Some(Value::Array(branches)) = object.get("oneOf") {
            let matches = branches
                .iter()
                .filter(|branch| self.branch_valid(branch, instance))
                .count();
            if matches != 1 {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("`oneOf` matched {matches} branches, exactly 1 required"),
                });
            }
        }

        if let Some(condition) = object.get("if") {
            if self.branch_valid(condition, instance) {
                if let Some(then) = object.get("then") {
                    self.validate(then, instance, path, errors);
                }
            }
        }
    }

    fn branch_valid(&self, schema: &Value, instance: &Value) -> bool {
        let mut errors = Vec::new();
        self.validate(schema, instance, "", &mut errors);
        errors.is_empty()
    }

    fn validate_string(
        &self,
        schema: &Map<String, Value>,
        text: &str,
        path: &str,
        errors: &mut Vec<SchemaError>,
    ) {
        if let Some(minimum) = schema.get("minLength").and_then(Value::as_u64) {
            let length = text.chars().count() as u64;
            if length < minimum {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("`{text}` is {length} characters, minimum {minimum}"),
                });
            }
        }
        if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
            match Regex::new(pattern) {
                Ok(regex) if !regex.is_match(text) => errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("`{text}` does not match `{pattern}`"),
                }),
                Ok(_) => {}
                Err(error) => errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("schema pattern `{pattern}` is invalid: {error}"),
                }),
            }
        }
    }

    fn validate_array(
        &self,
        schema: &Map<String, Value>,
        array: &[Value],
        path: &str,
        errors: &mut Vec<SchemaError>,
    ) {
        if let Some(minimum) = schema.get("minItems").and_then(Value::as_u64) {
            if (array.len() as u64) < minimum {
                errors.push(SchemaError {
                    path: path.to_string(),
                    message: format!("{} item(s), minimum {minimum}", array.len()),
                });
            }
        }
        if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for (index, item) in array.iter().enumerate() {
                let key = serde_json::to_string(item).unwrap_or_default();
                if !seen.insert(key) {
                    errors.push(SchemaError {
                        path: format!("{path}[{index}]"),
                        message: "duplicate item in a `uniqueItems` array".to_string(),
                    });
                }
            }
        }
        if let Some(items) = schema.get("items") {
            if !items.is_object() {
                return;
            }
            for (index, item) in array.iter().enumerate() {
                self.validate(items, item, &format!("{path}[{index}]"), errors);
            }
        }
    }

    fn validate_object(
        &self,
        schema: &Map<String, Value>,
        map: &Map<String, Value>,
        path: &str,
        errors: &mut Vec<SchemaError>,
    ) {
        if let Some(Value::Array(required)) = schema.get("required") {
            for key in required.iter().filter_map(Value::as_str) {
                if !map.contains_key(key) {
                    errors.push(SchemaError {
                        path: join(path, key),
                        message: "required property is missing".to_string(),
                    });
                }
            }
        }

        let properties = schema.get("properties").and_then(Value::as_object);
        if let Some(properties) = properties {
            for (key, subschema) in properties {
                if let Some(value) = map.get(key) {
                    self.validate(subschema, value, &join(path, key), errors);
                }
            }
        }

        let declared: BTreeSet<&str> = properties
            .into_iter()
            .flat_map(|properties| properties.keys().map(String::as_str))
            .collect();

        if let Some(additional) = schema.get("additionalProperties") {
            for (key, value) in map {
                if declared.contains(key.as_str()) {
                    continue;
                }
                match additional {
                    Value::Bool(false) => errors.push(SchemaError {
                        path: join(path, key),
                        message: "property is not allowed (`additionalProperties: false`)"
                            .to_string(),
                    }),
                    Value::Bool(true) => {}
                    schema_value => {
                        self.validate(schema_value, value, &join(path, key), errors);
                    }
                }
            }
        }

        if let Some(property_names) = schema.get("propertyNames") {
            for key in map.keys() {
                self.validate(
                    property_names,
                    &Value::String(key.clone()),
                    &join(path, key),
                    errors,
                );
            }
        }
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
