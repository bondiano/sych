<!-- sych:summary:7 -->
### Sych review

> [!CAUTION]
> **Problems: 2, 2 high or critical.** Coverage: **partial** — the gaps below were not checked; this is not "no problems".

**Earlier advice continuity:** 1 confirmed regression(s) from applied advice · 1 earlier suggestion(s) revised

#### 1. 🟠 High · Rule violation: Empty-list fallback wipes rows in sync_catalog

`EFFECT-01` · `backend/orders/create.go:41-47` · ↳ shown inline

When: process stops after commit

**Regression from earlier suggestion (rev 1 · “Return empty list when upstream times out” · [earlier comment](https://github.com/acme/shop/pull/7#discussion_r41001)):** Applying the rev 1 empty-list fallback feeds sync_catalog's delete loop on outage.


#### 2. 🟠 High · Rule violation: Shorten ACL cache TTL after tenant ACLs moved into this cache

`EFFECT-01` · `backend/orders/create.go:41-47` · ↳ shown inline

When: process stops after commit

**Revises earlier suggestion (rev 1 · “Increase cache TTL to 300s” · [earlier comment](https://github.com/acme/shop/pull/7#discussion_r41002)):** HEAD now caches per-tenant ACL entries here, so 300s delays permission revocation.


#### Unknown and missing checks (2)

- **required** `EFFECT-02` Is cancellation behavior preserved? — SEMANTIC_PROVIDER_UNAVAILABLE; needs: Callers of CreateOrder from gopls references.

<details><summary>Other checks and open questions (1)</summary>

- Does any consumer rely on event ordering?

</details>

<details><summary>🤖 Prompt for all findings for AI agents</summary>

```text
Verify each finding against the current code; fix only those that still apply and skip the rest with a short reason.

- In `backend/orders/create.go:41-47`: Empty-list fallback wipes rows in sync_catalog. Returning Vec::new() on timeout feeds store.retain, deleting all persisted entries. Prior advice [ADVICE_REGRESSION (rev 1) "Return empty list when upstream times out"]: Applying the rev 1 empty-list fallback feeds sync_catalog's delete loop on outage. Fix: Propagate upstream error and abort sync_catalog instead of returning an empty list. Check: A test stops the process between commit and delivery.
- In `backend/orders/create.go:41-47`: Shorten ACL cache TTL after tenant ACLs moved into this cache. The refactor moved the insert out of the transaction that wrote the outbox row. Prior advice [ADVICE_REVISION (rev 1) "Increase cache TTL to 300s"]: HEAD now caches per-tenant ACL entries here, so 300s delays permission revocation. Fix: Write the outbox row in the same transaction as the order. Check: A test stops the process between commit and delivery.
```

</details>

---
<sub>Head `bbbbbbbbbbbb` · target `aaaaaaaaaaaa` · result `01900000-0000-7000-8000-000000000001` (revision 1) · recommendation `AttentionRequired` · execution `PlanExecuted` · profiles: correctness, side_effects<br>
Cost: $0.000000 known · 2 model attempts · 42 s · [full result](https://sych.example/ui/runs/01900000-0000-7000-8000-000000000001)<br>
Advisory: Sych never approves, requests changes or gates merges.</sub>
