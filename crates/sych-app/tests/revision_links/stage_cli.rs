use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn revision_continuity_stage_rejects_replay_flag() {
    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .args([
            "eval",
            "measure",
            "--suite",
            "eval/quality/dev",
            "--stage",
            "revision-continuity",
            "--provider-script",
            "eval/quality/stages/scripted-pr-revision-continuity-v1.json",
            "--replay",
            "eval/quality/stages/baseline-pr-revision-continuity-v1.json",
        ])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
        .expect("run sych eval measure");
    assert!(
        !out.status.success(),
        "expected --replay with --stage revision-continuity to fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--replay is not used by --stage revision-continuity"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn revision_continuity_stage_rejects_non_unit_runs_and_empty_variants() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .args([
            "eval",
            "measure",
            "--suite",
            "eval/quality/dev",
            "--stage",
            "revision-continuity",
            "--stage-input",
            "eval/quality/stages/revision-continuity-v1.json",
            "--provider-script",
            "eval/quality/stages/scripted-pr-revision-continuity-v1.json",
            "--runs",
            "5",
        ])
        .current_dir(&repo_root)
        .output()
        .expect("run sych eval measure --runs 5");
    assert!(!out.status.success(), "expected --runs 5 to fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--runs must be 1 for --stage revision-continuity"),
        "unexpected stderr: {stderr}"
    );

    let tmp = tempfile::tempdir().expect("tmp");
    let empty_input = tmp.path().join("empty-variants.json");
    fs::write(
        &empty_input,
        serde_json::json!({
            "schema_version": 1,
            "suite": "eval/quality/dev",
            "payload": {
                "stage": "revision_continuity",
                "cases": [{
                    "case_id": "empty-case",
                    "language": "rust",
                    "prior_suggestions": [],
                    "variants": []
                }]
            }
        })
        .to_string(),
    )
    .expect("write input");
    let report_path = tmp.path().join("report.json");
    let empty_out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .args([
            "eval",
            "measure",
            "--suite",
            "eval/quality/dev",
            "--stage",
            "revision-continuity",
            "--stage-input",
        ])
        .arg(&empty_input)
        .args([
            "--provider-script",
            "eval/quality/stages/scripted-pr-revision-continuity-v1.json",
            "--output",
        ])
        .arg(&report_path)
        .current_dir(&repo_root)
        .output()
        .expect("run empty variants case");
    assert!(
        empty_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&empty_out.stderr)
    );
    let report_text = fs::read_to_string(&report_path).expect("read report");
    assert!(
        report_text.contains("empty variants list"),
        "expected empty variants error in report: {report_text}"
    );
}
