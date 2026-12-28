//! Shared local checkout fixture server, git/store helpers, and isolated runner for `#371`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::response::{Html, IntoResponse, Redirect};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use sych_adapters::execution::{
    BrowserRuntimeConfig, CapturedArtifact, IsolatedRunner, SideRunOutput, SideRunRequest,
    TypedCheckRuntime, execute_typed_plan, materialize_fresh_workspace,
};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::{render, review, storage};
use sych_core::config::{Execution, ServerConfig};
use sych_core::typed_checks::{TypedCheckPlan, TypedChecksProfile};
use sych_core::{Redactor, SourceSide};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::Builder;

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

pub fn commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn store_in(dir: &Path) -> StoreConfig {
    let store = StoreConfig {
        database: Database::Sqlite(dir.join("sych.db")),
        artifacts: dir.join("artifacts"),
    };
    storage::block_on(Storage::migrate(&store))
        .expect("runtime")
        .expect("migrate");
    store
}

pub fn sample_browser_execution(enabled: bool, allowed: bool) -> Execution {
    let example_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/personal/browser-checks.yaml");
    let yaml = fs::read_to_string(&example_path).expect("read example browser config");
    let mut cfg = ServerConfig::parse("browser-checks.yaml", &yaml).expect("example config valid");
    assert_eq!(cfg.execution.problems(), Vec::new());
    cfg.execution.enabled = enabled;
    if !allowed {
        cfg.execution.allowed_profiles.clear();
    }

    cfg.execution
}

#[derive(Clone)]
pub struct CheckoutAppState {
    pub mode: String,
    pub order_seq: Arc<AtomicUsize>,
}

pub async fn checkout_page(State(state): State<CheckoutAppState>) -> impl IntoResponse {
    if state.mode == "redirect_external" {
        return Redirect::temporary("https://evil.example/phish").into_response();
    }

    let button_bg = if state.mode == "visual_only" {
        "#16a34a"
    } else {
        "#2563eb"
    };
    let render_confirmation = state.mode != "missing_confirmation";
    let login_failed = state.mode == "login_failed";
    let leak_unmasked = state.mode == "leak_unmasked_credential";

    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Checkout Fixture</title>
  <style>
    body {{ font-family: sans-serif; margin: 24px; background: #ffffff; color: #111827; }}
    #submit-order {{ background: {button_bg}; color: #ffffff; padding: 10px 16px; border: 0; border-radius: 4px; }}
    #confirmation {{ display: none; margin-top: 16px; padding: 12px; background: #ecfdf5; }}
  </style>
</head>
<body>
  <h1>Checkout</h1>
  <div id="storage-check"></div>
  <input id="customer-email" type="email" />
  <input id="password" type="password" />
  <select id="shipping-method">
    <option value="standard">Standard</option>
    <option value="express">Express</option>
  </select>
  <button id="submit-order" type="button">Place order</button>
  <div id="confirmation"></div>
  <div id="leak-slot"></div>
  <script>
    (function() {{
      var hadStorage = Boolean(localStorage.getItem('sych_round_marker')) || document.cookie.includes('sych_round=');
      document.getElementById('storage-check').textContent = hadStorage ? 'DIRTY_STORAGE' : 'CLEAN_STORAGE';
      localStorage.setItem('sych_round_marker', 'round-used');
      document.cookie = 'sych_round=1; path=/';

      document.getElementById('submit-order').addEventListener('click', async function() {{
        var email = document.getElementById('customer-email').value;
        var password = document.getElementById('password').value;
        var shipping = document.getElementById('shipping-method').value;
        if (password) {{
          console.log('auth debug token=ghp_canarytoken1234567890abcdef123456 pass=' + password);
        }}
        if ({leak_unmasked}) {{
          document.getElementById('leak-slot').textContent = 'Leaked: ' + password;
        }}
        var res = await fetch('/api/checkout', {{
          method: 'POST',
          headers: {{ 'content-type': 'application/json' }},
          body: JSON.stringify({{ email: email, shipping: shipping }})
        }});
        var data = await res.json();
        if ({login_failed}) {{
          var el = document.getElementById('confirmation');
          el.textContent = 'Login required';
          el.style.display = 'block';
          return;
        }}
        if ({render_confirmation}) {{
          var conf = document.getElementById('confirmation');
          conf.textContent = 'Order confirmed: ' + data.order_id + ' (' + shipping + ')';
          conf.style.display = 'block';
        }}
      }});
    }})();
  </script>
</body>
</html>"#
    );
    Html(html).into_response()
}

pub async fn api_checkout(State(state): State<CheckoutAppState>) -> Json<serde_json::Value> {
    let n = state.order_seq.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({
        "status": "ok",
        "order_id": format!("ord-{n}")
    }))
}

pub struct CheckoutBrowserRunner {
    pub calls: AtomicUsize,
    browser_executable_override: Option<PathBuf>,
}

impl CheckoutBrowserRunner {
    pub fn new(browser_executable_override: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            browser_executable_override,
        })
    }
}

impl IsolatedRunner for CheckoutBrowserRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (_dir, _root, workspace, left_out) =
            materialize_fresh_workspace(req.snapshot, req.side)?;
        let mode = fs::read_to_string(workspace.join("checkout_mode.txt"))
            .map_err(|e| format!("missing checkout_mode.txt: {e}"))?
            .trim()
            .to_owned();
        let policy = req
            .profile
            .typed_checks
            .as_ref()
            .ok_or_else(|| "missing typed_checks policy".to_owned())?;
        let plan = req
            .typed_checks
            .ok_or_else(|| "missing typed_checks plan".to_owned())?;
        let round = req.env.iter().find_map(|(k, v)| {
            (k == "SYCH_OBSERVATION_ROUND")
                .then(|| v.parse().ok())
                .flatten()
        });

        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let (stdout, artifacts) = rt.block_on(run_checkout_round(CheckoutRoundInput {
            mode,
            policy,
            plan,
            label: req.label,
            side: req.side,
            round,
            seed: req.profile.seed.as_deref(),
            browser_exe: self.browser_executable_override.as_deref(),
        }))?;

        Ok(SideRunOutput {
            stdout,
            exit: None,
            left_out,
            artifacts,
        })
    }
}

struct CheckoutRoundInput<'a> {
    mode: String,
    policy: &'a TypedChecksProfile,
    plan: &'a TypedCheckPlan,
    label: &'a str,
    side: SourceSide,
    round: Option<u32>,
    seed: Option<&'a str>,
    browser_exe: Option<&'a Path>,
}

async fn run_checkout_round(
    input: CheckoutRoundInput<'_>,
) -> Result<(String, Vec<CapturedArtifact>), String> {
    let CheckoutRoundInput {
        mode,
        policy,
        plan,
        label,
        side,
        round,
        seed,
        browser_exe,
    } = input;
    let state = CheckoutAppState {
        mode,
        order_seq: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/checkout", get(checkout_page))
        .route("/api/checkout", post(api_checkout))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let origin = format!("http://{addr}");
    let exec = execute_typed_plan(
        policy,
        plan,
        &TypedCheckRuntime {
            http_base_url: None,
            sql_db_path: None,
            functional_handler: None,
            browser: BrowserRuntimeConfig {
                origin: Some(&origin),
                side: Some(side),
                round,
                seed,
                browser_executable: browser_exe,
                ..Default::default()
            },
        },
        Redactor::builtin(),
    )
    .await;
    server.abort();

    if !exec.gaps.is_empty() {
        return Err(format!("browser check gaps: {:?}", exec.gaps));
    }

    let wire = exec.to_wire_json(label, seed).map_err(|e| e.to_string())?;
    Ok((wire, exec.captured_artifacts))
}

pub fn run_browser_review(
    repo: &Path,
    base: &str,
    head: &str,
    fork: bool,
    exec: Execution,
    runner: Arc<dyn IsolatedRunner>,
) -> render::Report {
    let store_dir = TempDir::new().expect("store");
    let mut req = review::Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: base.into(),
            head: head.into(),
            diff_base: None,
            fork,
        },
        Some(ModelSelection::Fake),
    );
    req.semantic = Switch::Off;
    req.execution = Some(exec);
    req.isolated_runner = Some(runner);
    review::run_with_candidates(&req, Some(store_in(store_dir.path())))
        .expect("review completes")
        .report
}
