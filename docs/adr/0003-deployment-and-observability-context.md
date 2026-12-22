# ADR 0003. Bounded deployment and observability context from pinned snapshots

**Status:** accepted, December 21, 2026. **Affects:** `sych-core` (`deploy_context`, `broker`, `secrets`, `analysis`), `sych-adapters` (`deploy_context`, `lint`), `sych-app` (`review`, `render`), and `.sych/config.yaml` (`deploy_context`).

## Context

Code changes in monorepos frequently break contracts declared outside the changed source files: renaming a metric leaves an unchanged Prometheus alert or Grafana dashboard querying the old name, adding a Kubernetes API or cloud resource call exceeds the service's bound `Role` or IAM policy, or changing a port or readiness endpoint drifts from the deployment manifest.

At the same time, Sych's isolation boundary (`INV-17`, [SERVER.md](../SERVER.md)) forbids live cluster credentials and repository code execution during review, and naive full-repository retrieval leaks unrelated services' definitions and secret values into model prompts while exhausting token budgets.

## Package-to-Service Mapping Comparison

We compared four strategies for mapping changed monorepo packages to their deployment manifests, permission declarations, and observability contracts:

| Strategy | Strengths | Weaknesses | Role in Sych |
|---|---|---|---|
| **1. Explicit service catalog only** (`.sych/config.yaml` / `catalog-info.yaml`) | Deterministic, zero false cross-service matches, handles arbitrary paths and shared libraries | Requires manual onboarding and drifts when services are added or renamed | **Tier 1 (highest precedence)** from trusted `TARGET_TIP` `.sych/config.yaml` |
| **2. Path/directory convention only** (`services/<name>`, `apps/<name>`, `cmd/<name>`) | Zero configuration, fast | Misses centralized `deploy/`, `k8s/`, `helm/`, `monitoring/alerts.yaml`; collides on generic names (`api`, `web`, `core`, `common`, `shared`) | **Tier 3 fallback** with strict token-boundary matching and a generic-name stop-list |
| **3. Full-repository literal grep over diff symbols** | Surfaces cross-directory alert rules referencing renamed metrics | Cannot link code changes to K8s `Deployment`/`ServiceAccount`/`Role` (no shared source symbols); explodes on high fan-out strings and leaks adjacent services in shared files | **Scoped metric-diff lookup only**, restricted to classified observability files with per-rule line slicing |
| **4. Hybrid 3-tier mapping** (Explicit policy -> Build/workspace dependency graph & structural K8s/Dockerfile links -> Bounded convention + scoped metric-diff lookup) | Works out of the box, isolates unrelated services, supports shared libraries, honors `TARGET_TIP` overrides, and reports unmapped/truncated scopes explicitly | Moderate static parser surface (YAML multi-doc, TF blocks, build manifests) | **Selected design** |

## Decision

1. **Git-pinned and CI-artifact boundary only:** Retrieve deployment manifests (Kubernetes, Helm/Kustomize templates, Dockerfiles, Terraform), permission declarations (Kubernetes `ServiceAccount` -> `RoleBinding`/`ClusterRoleBinding` -> `Role`/`ClusterRole`, `NetworkPolicy`, Terraform/JSON IAM), and observability contracts (`PrometheusRule`, Alertmanager rules YAML, `ServiceMonitor`/`PodMonitor`, Grafana dashboards, OpenSLO, Terraform alarms) strictly from the pinned `LocalSnapshot` (`HEAD`, `DIFF_BASE`, `TARGET_TIP`) plus already-imported `kubernetes_rendered` and `terraform_plan` CI artifacts. Never ask for live cluster credentials.
2. **Hybrid 3-tier bounded mapping:**
   - Explicit `deploy_context.services` entries in trusted `TARGET_TIP` `.sych/config.yaml` take precedence so a PR head cannot hide or widen its own mapping.
   - Zero-config discovery resolves changed files to package manifests (`Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml`, Backstage `catalog-info.yaml`) or service directories, propagates shared-library edits through workspace path/package dependencies and available `HEAD` SCIP references, rejects generic names for fuzzy cross-directory matching, and caps fan-out at `deploy_context.max_services` (recording `SERVICE_FANOUT_TRUNCATED` when cut).
3. **Per-document and per-rule slicing + strict secret hygiene:**
   - Multi-document YAML manifests and shared multi-service alert files are sliced to the exact matching document or `- alert:` / panel / Terraform resource block so unrelated services never enter the prompt.
   - `Secret`, `SealedSecret`, and `SopsSecret` YAML documents, `ConfigMap` values, `*.tfvars`, `*.sops.*`, `*.enc.*`, secret filenames, and literal Kubernetes `env[].value` blocks are never attached as source spans; `Redactor` also redacts multi-line YAML `name: <secret_key>\nvalue: <secret>` pairs at egress.
4. **Revision-pinned evidence and explicit missing context:**
   - `DeployContextFacts` emits `EvidenceKind::Infrastructure` bound to `head_oid` and `target_tip_oid`, and every attached artifact records its `side`, `commit_oid`, and `blob_oid`.
   - Unchanged alerts referencing a removed or renamed metric enter `ContextBroker` with `Priority::Refuting`; matched service manifests, permissions, and monitors enter as `Priority::Supporting`.
   - Missing manifests, missing permissions, missing observability contracts, unrendered Helm/Kustomize templates (`{{`), unmapped packages, omitted secret bodies, and the snapshot-only boundary (`REPOSITORY_SNAPSHOT_ONLY`) are recorded explicitly in facts, evidence, packet gaps, prompts, and Markdown reports without falsely marking ordinary reviews `coverage: PARTIAL`.
5. **Reuse pinned #246 analyzers:**
   - Reuse already-collected `LintFacts` (`kubeconform`, `hadolint`, `shellcheck`, `arbitre`, `zizmor`) for changed infra files with zero duplicate runs, and invoke pinned offline `kubeconform`, `hadolint`, and `shellcheck` on attached unchanged service files when `--semantic on` and `deploy_context.run_analyzers` is enabled, surfacing CRD-unchecked limitations and `BackendStatus::Unsupported` honestly without polluting changed-file lint findings.

## Considered Options

- **Live read-only Kubernetes/Prometheus API connector in `sych.yaml`:** rejected to preserve Sych's zero-cluster-credential security invariant (`INV-17`) and reproducible offline snapshot model; runtime/dry-run cluster evidence continues to enter through revision-bound CI imports (`kubernetes_rendered`).
- **Dedicated generic obligation and extra LLM pass (`DEPLOY-OBS-CONTRACT`):** rejected for now to avoid spending extra model calls and creating noisy `UNKNOWN` obligations on unrelated PRs; attaching bounded context and a concise prompt rule to existing `discovery`/`verify` passes keeps cost delta small and works seamlessly with reviewer panels.

## Consequences

- Leaving `deploy_context` at its defaults omits it from `PolicySnapshot`, preserving existing policy hashes, and repositories with no infra/observability surface or metric changes incur zero prompt tokens.
- Renamed metrics reliably surface their unchanged alert rules while unrelated services and secret values remain excluded from model input, JSON artifacts, and Markdown reports.
- See [docs/ANALYSIS.md](../ANALYSIS.md#deployment-and-observability-context-measurements-2026-12-21) for measured quality, cost, and runtime impact on targeted regression pairs.
