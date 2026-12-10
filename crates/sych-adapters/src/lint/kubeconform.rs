//! `kubeconform -output json -verbose` as diagnostics. kubeconform names a resource, not a line:
//! a finding is anchored in the YAML document of its resource at the last key of its JSON path
//! that the text shows. A resource whose kind has no pinned schema is unchecked, never valid.

use std::fs;
use std::path::Path;

use serde::Deserialize;
use sych_core::CiDiagnostic;

#[derive(Deserialize)]
struct Report {
    resources: Vec<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    filename: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    status: String,
    #[serde(default)]
    msg: String,
    #[serde(default, rename = "validationErrors")]
    validation_errors: Vec<Violation>,
}

#[derive(Deserialize)]
struct Violation {
    path: String,
    msg: String,
}

pub(super) struct Parsed {
    pub(super) diagnostics: Vec<CiDiagnostic>,
    /// One limitation per resource whose kind has no pinned schema.
    pub(super) unchecked: Vec<String>,
    /// Resources checked against a schema, valid or not.
    pub(super) validated: usize,
}

/// `root` holds the linted files under the repository paths the report names.
pub(super) fn parse(text: &str, root: &Path) -> Result<Parsed, String> {
    let text = text.trim();
    let resources = if text.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str::<Report>(text)
            .map_err(|e| e.to_string())?
            .resources
    };
    let mut parsed = Parsed {
        diagnostics: Vec::new(),
        unchecked: Vec::new(),
        validated: 0,
    };
    // Only repository files were passed; anything else is not read.
    for r in resources
        .into_iter()
        .filter(|r| !r.filename.starts_with('/') && !r.filename.contains(".."))
    {
        let source = fs::read_to_string(root.join(&r.filename)).unwrap_or_default();
        let what = format!("{} {} {}", r.version, r.kind, r.name);
        let mut push = |line: u32, code: &str, message: String| {
            parsed.diagnostics.push(CiDiagnostic {
                code_ref: None,
                path: r.filename.clone(),
                line,
                level: "error".into(),
                code: Some(format!("kubeconform::{code}")),
                message: message.chars().take(300).collect(),
            });
        };
        match r.status.as_str() {
            "statusValid" => parsed.validated += 1,
            "statusInvalid" if r.validation_errors.is_empty() => {
                parsed.validated += 1;
                let line = anchor(&source, &r.kind, &r.name, "", "");
                push(line, "schema", format!("{what}: does not match its schema"));
            }
            "statusInvalid" => {
                parsed.validated += 1;
                for v in &r.validation_errors {
                    let line = anchor(&source, &r.kind, &r.name, &v.path, &v.msg);
                    push(line, "schema", format!("{what}: {}: {}", v.path, v.msg));
                }
            }
            "statusError" if r.msg.starts_with("could not find schema") => {
                parsed.unchecked.push(format!(
                    "kubeconform has no pinned schema for {} {} in {}: not validated",
                    r.version, r.kind, r.filename
                ));
            }
            "statusError" => {
                // shortcut: a YAML error's line counts from its document, taken as the file's;
                // exact for single-document files.
                let line = r
                    .msg
                    .split("line ")
                    .nth(1)
                    .and_then(|rest| rest.split(':').next()?.parse().ok())
                    .unwrap_or(1);
                push(line, "error", r.msg.clone());
            }
            // `statusEmpty` documents and kinds skipped on request carry nothing to check.
            _ => {}
        }
    }
    Ok(parsed)
}

/// The 1-based line of the resource `kind`/`name` in `source`: its document's `kind:` line,
/// then each mapping key of `path` in turn, then the property an "additional properties" `msg`
/// names, as far as each is found.
fn anchor(source: &str, kind: &str, name: &str, path: &str, msg: &str) -> u32 {
    let lines: Vec<&str> = source.lines().collect();
    let mut docs = Vec::new();
    let mut start = 0;
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("---") {
            docs.push((start, i));
            start = i + 1;
        }
    }
    docs.push((start, lines.len()));
    let has =
        |&(s, e): &(usize, usize), want: &str| lines[s..e].iter().any(|l| l.trim_end() == want);
    let kind_line = format!("kind: {kind}");
    let name_line = format!("  name: {name}");
    let (start, end) = docs
        .iter()
        .find(|d| has(d, &kind_line) && has(d, &name_line))
        .or_else(|| docs.iter().find(|d| has(d, &kind_line)))
        .copied()
        .unwrap_or((0, lines.len()));
    let mut at = key_line(&lines, start, end, "kind").unwrap_or(start);
    let mut from = start;
    let property = msg
        .strip_prefix("additional properties '")
        .and_then(|rest| rest.split('\'').next());
    for key in path
        .split('/')
        .filter(|k| !k.is_empty() && k.parse::<usize>().is_err())
        .chain(property)
    {
        if let Some(found) = key_line(&lines, from, end, key) {
            at = found;
            from = found + 1;
        }
    }
    u32::try_from(at + 1).unwrap_or(u32::MAX)
}

/// The first line in `from..end` that sets `key`, also as the first key of a list item.
fn key_line(lines: &[&str], from: usize, end: usize, key: &str) -> Option<usize> {
    (from..end).find(|&i| {
        let line = lines[i].trim_start();
        let line = line
            .strip_prefix("- ")
            .unwrap_or(line)
            .trim_start_matches(['"', '\'']);
        line.strip_prefix(key)
            .is_some_and(|rest| rest.trim_start_matches(['"', '\'']).starts_with(':'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: shop\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\nspec:\n  replicas: \"three\"\n  template:\n    spec:\n      containers:\n        - name: web\n          image: nginx\n          unknownField: 1\n---\napiVersion: monitoring.coreos.com/v1\nkind: ServiceMonitor\nmetadata:\n  name: web\n";

    #[test]
    fn findings_are_anchored_in_their_document_and_missing_schemas_are_unchecked() {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir_all(root.path().join("k8s")).expect("mkdir");
        fs::write(root.path().join("k8s/app.yaml"), APP).expect("write");
        let report = r#"{"resources":[
          {"filename":"k8s/app.yaml","kind":"ServiceMonitor","name":"web","version":"monitoring.coreos.com/v1","status":"statusError","msg":"could not find schema for ServiceMonitor"},
          {"filename":"k8s/app.yaml","kind":"Namespace","name":"shop","version":"v1","status":"statusValid","msg":""},
          {"filename":"k8s/app.yaml","kind":"Deployment","name":"web","version":"apps/v1","status":"statusInvalid","msg":"problem validating schema","validationErrors":[
            {"path":"/spec/replicas","msg":"got string, want null or integer"},
            {"path":"/spec/template/spec/containers/0","msg":"additional properties 'unknownField' not allowed"}]},
          {"filename":"k8s/broken.yaml","kind":"","name":"","version":"","status":"statusError","msg":"error unmarshalling resource: error converting YAML to JSON: yaml: line 4: did not find expected ',' or ']'"},
          {"filename":"/etc/outside.yaml","kind":"Secret","name":"x","version":"v1","status":"statusValid","msg":""}
        ]}"#;
        let parsed = parse(report, root.path()).expect("parses");
        assert_eq!(parsed.validated, 2);
        assert_eq!(
            parsed.unchecked,
            [
                "kubeconform has no pinned schema for monitoring.coreos.com/v1 ServiceMonitor in k8s/app.yaml: not validated"
            ]
        );
        let at: Vec<(&str, u32, &str)> = parsed
            .diagnostics
            .iter()
            .map(|d| (d.path.as_str(), d.line, d.code.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            at,
            [
                ("k8s/app.yaml", 11, "kubeconform::schema"),
                ("k8s/app.yaml", 17, "kubeconform::schema"),
                ("k8s/broken.yaml", 4, "kubeconform::error"),
            ]
        );
        assert!(
            parsed.diagnostics[0]
                .message
                .starts_with("apps/v1 Deployment web: /spec/replicas")
        );
        assert_eq!(
            parse("", root.path()).expect("nothing").diagnostics,
            [] as [CiDiagnostic; 0]
        );
        assert!(parse("not json", root.path()).is_err());
    }
}
