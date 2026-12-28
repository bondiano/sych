//! End-to-end integration tests and two-worker pilot harness for Issue #372:
//! reproducible runtime environments, scoped clean template caching, fenced worker dispatch,
//! failure/reaping/cancellation guarantees, multi-tenant & authorization isolation, and local
//! fallback preservation.

mod runtime_workers {
    mod ac1_env;
    mod ac2_two_workers;
    mod ac3_fencing;
    mod ac4_security;
    mod ac5_pilot;
    mod helpers;
}
