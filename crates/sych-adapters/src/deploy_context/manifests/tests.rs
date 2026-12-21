//! Unit tests for YAML multi-doc splitting, workload env-span hygiene, image credential
//! sanitization, and Terraform block comment handling.

use super::k8s_index::{safe_workload_span, sanitize_image_ref};
use super::{YamlDoc, parse_tf_blocks, split_yaml_docs};

#[test]
fn split_yaml_docs_preserves_exact_one_based_line_numbers() {
    let yaml = "\
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
---
apiVersion: v1
kind: Secret
metadata:
  name: orders-creds
stringData:
  password: secret-value
";
    let docs = split_yaml_docs(yaml);
    assert_eq!(docs.len(), 2);
    assert_eq!((docs[0].start_line, docs[0].end_line), (2, 5));
    assert_eq!((docs[1].start_line, docs[1].end_line), (7, 12));
}

#[test]
fn split_yaml_docs_handles_inline_marker_doc_end_and_indented_ellipsis() {
    let inline = "--- {apiVersion: v1, kind: Pod}\n";
    let docs = split_yaml_docs(inline);
    assert_eq!(docs.len(), 1);
    assert_eq!((docs[0].start_line, docs[0].end_line), (1, 1));
    assert_eq!(docs[0].text, "{apiVersion: v1, kind: Pod}");

    let end_marker = "a: 1\n...\nb: 2\n";
    let docs = split_yaml_docs(end_marker);
    assert_eq!(docs.len(), 2);
    assert_eq!((docs[0].start_line, docs[0].end_line), (1, 1));
    assert_eq!(docs[0].text, "a: 1");
    assert_eq!((docs[1].start_line, docs[1].end_line), (3, 3));
    assert_eq!(docs[1].text, "b: 2");

    let literal_ellipsis = "\
apiVersion: v1
kind: ConfigMap
data:
  note: |
    first line
    ...
";
    let docs = split_yaml_docs(literal_ellipsis);
    assert_eq!(docs.len(), 1);
    assert_eq!((docs[0].start_line, docs[0].end_line), (1, 6));
    assert!(docs[0].text.ends_with("    ..."), "{}", docs[0].text);
}

#[test]
fn safe_workload_span_excludes_literal_env_value_blocks() {
    let doc = YamlDoc {
        start_line: 1,
        end_line: 12,
        text: "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
spec:
  template:
    spec:
      containers:
        - name: orders
          env:
            - name: UNUSUAL_CUSTOM_KEY
              value: \"canary-secret-123\""
            .into(),
    };
    assert_eq!(safe_workload_span(&doc, true), Some((1, 9)));
}

#[test]
fn safe_workload_span_handles_dash_env_quoted_env_same_indent_and_comments() {
    let dash_env = YamlDoc {
        start_line: 1,
        end_line: 6,
        text: "\
spec:
  containers:
    - env:
        - name: K
          value: \"secret\"
      name: orders"
            .into(),
    };
    assert_eq!(safe_workload_span(&dash_env, true), Some((1, 2)));

    let same_indent = YamlDoc {
        start_line: 1,
        end_line: 6,
        text: "\
spec:
  containers:
    - name: orders
      \"env\":
      - name: K
        value: \"secret\""
            .into(),
    };
    assert_eq!(safe_workload_span(&same_indent, true), Some((1, 3)));

    let comment_only = YamlDoc {
        start_line: 1,
        end_line: 7,
        text: "\
spec:
  containers:
    - name: orders
      env:
        # value: placeholder
        - name: K
          valueFrom: {secretKeyRef: {name: s, key: k}}"
            .into(),
    };
    assert_eq!(safe_workload_span(&comment_only, false), Some((1, 7)));
}

#[test]
fn sanitize_image_ref_strips_credentials_including_slashes_and_keeps_digests() {
    assert_eq!(
        sanitize_image_ref("user:pass@registry.internal/team/app:1.2"),
        "registry.internal/team/app:1.2"
    );
    assert_eq!(
        sanitize_image_ref("user:p/ss@registry.internal/team/app:1.2"),
        "registry.internal/team/app:1.2"
    );
    assert_eq!(
        sanitize_image_ref("https://user:p/ss@registry.internal/team/app:1.2@sha256:deadbeef"),
        "https://registry.internal/team/app:1.2@sha256:deadbeef"
    );
    assert_eq!(
        sanitize_image_ref("ghcr.io/acme/orders@sha256:deadbeef"),
        "ghcr.io/acme/orders@sha256:deadbeef"
    );
    assert_eq!(
        sanitize_image_ref("nginx@sha256:deadbeef"),
        "nginx@sha256:deadbeef"
    );
}

#[test]
fn parse_tf_blocks_tracks_multiline_block_comments() {
    let tf = "\
resource \"aws_iam_policy\" \"orders\" {
  /*
    closing brace inside comment: }
    opening brace inside comment: {
  */
  name = \"orders-policy\"
}
";
    let blocks = parse_tf_blocks(tf);
    assert_eq!(blocks.len(), 1);
    assert_eq!((blocks[0].start_line, blocks[0].end_line), (1, 7));
    assert!(
        blocks[0].body.contains("orders-policy"),
        "{}",
        blocks[0].body
    );
}
