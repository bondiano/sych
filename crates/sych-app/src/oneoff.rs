//! One bounded structured model call outside a review, for a command such as `sych config learn`:
//! the models are resolved before any call, the call runs in a synthetic run of its own (the
//! ledger books every attempt against a run) under its purpose's budget and the tenant pools, and
//! the run is closed whatever the answer. No review result is stored.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sych_core::config::{Role, RunMode, ServerConfig};
use sych_core::model::{AttemptRecord, Limits, Prompt, Purpose, TaskFailure};
use sych_core::{PolicySnapshotId, RunId, SourceSnapshotId, Timestamp, sha256};
use sych_storage::{Partition, RunLedger, Storage, StorageError, TENANT_LOCAL};

use crate::args::ModelSelection;
use crate::backend::{self, ResolveError, Routing};
use crate::errors::Failure;

/// A command's resolved models and the purpose whose budget its call spends.
pub struct OneOff<'a> {
    pub routing: Routing,
    pub server: &'a ServerConfig,
    pub purpose: Purpose,
    /// The command, e.g. `config-learn`: the synthetic run's access scope and change key.
    pub scope: &'static str,
}

/// One call's answer and its attempts, booked in run `run_id`.
pub struct Called<T> {
    pub run_id: RunId,
    pub value: Result<T, TaskFailure>,
    pub attempts: Vec<AttemptRecord>,
}

impl<'a> OneOff<'a> {
    /// Resolves `models` with the profiles of `config`, as `sych tour` does; `fake` is refused,
    /// a one-off call has no deterministic stand-in.
    pub fn new(
        config: &Path,
        server: &'a ServerConfig,
        models: &ModelSelection,
        purpose: Purpose,
        scope: &'static str,
    ) -> anyhow::Result<Self> {
        let selected = match models {
            ModelSelection::Fake => {
                return Err(Failure::invalid(format!("{scope} needs a model profile")).into());
            }
            ModelSelection::Roles => None,
            ModelSelection::Profile(name) => Some(name.as_str()),
        };
        let routing = backend::routing(config, server, selected, false, RunMode::PersonalLocal)
            .map_err(|e| match e {
                ResolveError::Invalid(e) | ResolveError::Credentials(e) => Failure::invalid(e),
            })?;
        Ok(Self {
            routing,
            server,
            purpose,
            scope,
        })
    }

    /// One structured call of the reviewer role's chain in a new run of the local tenant under
    /// `purpose`'s run budget; the run then ends `FAILED` ("no review result"), like the model
    /// probe's. `schema` names the answer's JSON schema.
    pub async fn structured<T: Serialize + DeserializeOwned + JsonSchema>(
        &self,
        storage: &Storage,
        prompt: &Prompt,
        schema: &str,
    ) -> Result<Called<T>, StorageError> {
        let partition = Partition {
            tenant_id: TENANT_LOCAL.into(),
            access_scope: self.scope.into(),
        };
        let marker = sha256(self.scope.as_bytes());
        let run = storage
            .begin_run(
                &partition,
                self.scope,
                &SourceSnapshotId(marker.clone()),
                &PolicySnapshotId(marker),
                Timestamp::now(),
            )
            .await?;
        let ledger = RunLedger::new(storage, &run, Timestamp::now);
        let limits = Limits::new(&self.server.budgets, self.purpose);
        let router =
            (self.routing).router(&ledger, run.id, self.purpose, limits, None, BTreeMap::new());
        let outcome = router.structured::<T>(Role::Reviewer, prompt, schema).await;
        let reason = format!("{}: one-off model call; no review result", self.scope);
        storage.fail_run(&run, &reason, Timestamp::now()).await?;
        Ok(Called {
            run_id: run.id,
            value: outcome.value,
            attempts: outcome.attempts,
        })
    }
}
