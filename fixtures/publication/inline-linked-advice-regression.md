<!-- sych:inline:sha256:3333333333333333333333333333333333333333333333333333333333333333 -->
**[P1] Empty-list fallback wipes rows in sync_catalog** · `EFFECT-01`

**Regression from earlier suggestion (rev 1 · “Return empty list when upstream times out” · [earlier comment](https://github.com/acme/shop/pull/7#discussion_r41001)):** Applying the rev 1 empty-list fallback feeds sync_catalog's delete loop on outage.

Returning Vec::new() on timeout feeds store.retain, deleting all persisted entries. Transient upstream outage wipes the local catalog.

**Suggested:** Propagate upstream error and abort sync_catalog instead of returning an empty list.

<details><summary>🤖 Prompt for AI agents</summary>

```text
Verify each finding against the current code; fix only those that still apply and skip the rest with a short reason.

In `backend/orders/create.go:41-47`: Empty-list fallback wipes rows in sync_catalog. Returning Vec::new() on timeout feeds store.retain, deleting all persisted entries. Prior advice [ADVICE_REGRESSION (rev 1) "Return empty list when upstream times out"]: Applying the rev 1 empty-list fallback feeds sync_catalog's delete loop on outage. Fix: Propagate upstream error and abort sync_catalog instead of returning an empty list. Check: A test stops the process between commit and delivery.
```

</details>
