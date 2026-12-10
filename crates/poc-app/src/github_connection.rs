use crate::state::AppState;
use poc_adapters::github::GithubClient;
use poc_adapters::github_http::UreqTransport;
use poc_adapters::secrets::{CredentialStore, KeyringCredentialStore, Secret};
use poc_adapters::{DeviceCode, DeviceFlowClient, GithubError, HttpGithubClient, PollOutcome};
use poc_core::ids::ProjectId;
use poc_storage::Storage;
use std::collections::HashMap;
use std::sync::Arc;

pub const CREDENTIAL_SERVICE: &str = "github";
pub const CREDENTIAL_NAMESPACE: &str = "ProjectOperationsCockpit";

pub fn keyring_store() -> KeyringCredentialStore {
    KeyringCredentialStore::new(CREDENTIAL_NAMESPACE)
}

/// Builds one client per identity whose token is present in the credential
/// store. Identities never share a client or a token.
pub fn load_connections(
    storage: &Storage,
    store: &dyn CredentialStore,
) -> Result<HashMap<String, Arc<dyn GithubClient>>, String> {
    let mut clients: HashMap<String, Arc<dyn GithubClient>> = HashMap::new();
    for identity in storage
        .list_github_identities()
        .map_err(|e| e.to_string())?
    {
        let secret = match store.get(CREDENTIAL_SERVICE, &identity.credential_ref) {
            Ok(Some(secret)) => secret,
            Ok(None) => continue,
            Err(_) => {
                tracing::warn!(identity_id = %identity.id, "GitHub credential store read failed");
                continue;
            }
        };
        let client = HttpGithubClient::new(secret).map_err(|e| e.to_string())?;
        clients.insert(identity.id, Arc::new(client));
    }
    Ok(clients)
}

/// Resolves the client for a project: the identity pinned on its repository
/// wins; otherwise the active identity is used. A pinned-but-disconnected
/// identity is an error, never a silent fallback to a different account.
pub fn client_for_project(
    state: &AppState,
    project_id: &ProjectId,
) -> Result<Option<Arc<dyn GithubClient>>, String> {
    if state
        .storage
        .get_project(project_id)
        .map_err(|error| error.to_string())?
        .is_some_and(|project| !project.student_ids.is_empty())
    {
        // Background callers without a delegated operator may run local checks.
        return Ok(None);
    }
    let repositories = state
        .storage
        .list_repositories(project_id)
        .map_err(|e| e.to_string())?;
    if let Some(identity_id) = repositories
        .first()
        .and_then(|repository| repository.identity_ref.clone())
    {
        return Ok(state.github_for_identity(&identity_id));
    }
    Ok(state.active_github())
}

pub(crate) async fn brokered_repository_client(
    state: &AppState,
    actor: &poc_core::actors::Actor,
    project: &poc_core::domain::Project,
    repository: &poc_core::domain::RepositoryLink,
) -> crate::error::ApiResult<Option<Arc<dyn GithubClient>>> {
    if repository.provider == "github" && !project.student_ids.is_empty() {
        let (student, owner_id) = verified_student_owner(state, project, &repository.owner)?;
        let broker = crate::broker_client::BrokerClient::from_config(
            &state.storage,
            state.credential_store.as_ref(),
            &actor.id,
        )
        .map_err(crate::broker_api::broker_error)?;
        let api = broker
            .github_api_url()
            .map_err(crate::broker_api::broker_error)?;
        let lease = broker
            .create_git_lease(
                student.as_str(),
                project.id.as_str(),
                &repository.full_name(),
                "",
                &owner_id,
                false,
            )
            .await
            .map_err(crate::broker_api::broker_error)?;
        let client = poc_adapters::HttpGithubClient::with_transport(
            lease,
            api.as_str(),
            poc_adapters::github_http::UreqTransport::without_redirects(),
        );
        return Ok(Some(Arc::new(client)));
    }
    Ok(None)
}

pub(crate) async fn client_for_operator(
    state: &AppState,
    actor: &poc_core::actors::Actor,
    project: &poc_core::domain::Project,
) -> crate::error::ApiResult<Option<Arc<dyn GithubClient>>> {
    if let Some(repository) = state
        .storage
        .list_repositories(&project.id)?
        .into_iter()
        .next()
    {
        if let Some(client) = brokered_repository_client(state, actor, project, &repository).await?
        {
            return Ok(Some(client));
        }
    }
    client_for_project(state, &project.id).map_err(crate::error::ApiError::internal)
}

pub(crate) fn verified_student_owner(
    state: &AppState,
    project: &poc_core::domain::Project,
    owner: &str,
) -> crate::error::ApiResult<(poc_core::ids::StudentId, String)> {
    use crate::error::ApiError;
    let mut identity = None;
    for student_id in &project.student_ids {
        let Some(student) = state.storage.get_student(student_id)? else {
            continue;
        };
        if !student.archived
            && student
                .github_username
                .as_deref()
                .is_some_and(|login| login.eq_ignore_ascii_case(owner))
        {
            if let Some(account_id) = student.github_account_id {
                if identity.replace((student.id, account_id)).is_some() {
                    return Err(ApiError::conflict(
                        "The repository owner matches multiple students",
                    ));
                }
            }
        }
    }
    identity.ok_or_else(|| {
        ApiError::conflict("The repository owner must match a verified student on this project")
    })
}

pub fn store_token(
    store: &dyn CredentialStore,
    credential_ref: &str,
    token: &str,
) -> Result<(), String> {
    if credential_ref.trim().is_empty() {
        return Err("credential reference must not be empty".to_string());
    }
    store
        .set(CREDENTIAL_SERVICE, credential_ref, &Secret::new(token))
        .map_err(|e| e.to_string())
}

pub fn credential_present(
    store: &dyn CredentialStore,
    credential_ref: &str,
) -> Result<bool, String> {
    Ok(store
        .get(CREDENTIAL_SERVICE, credential_ref)
        .map_err(|e| e.to_string())?
        .is_some())
}

pub fn delete_token(store: &dyn CredentialStore, credential_ref: &str) -> Result<(), String> {
    store
        .delete(CREDENTIAL_SERVICE, credential_ref)
        .map_err(|e| e.to_string())
}

/// Device-flow seam so the authorization endpoints can be tested without
/// network access.
pub trait GithubDeviceFlow: Send + Sync {
    fn request_code(&self) -> Result<DeviceCode, GithubError>;
    fn poll(&self, device_code: &str) -> Result<PollOutcome, GithubError>;
}

pub struct LiveDeviceFlow {
    client: DeviceFlowClient<UreqTransport>,
}

impl LiveDeviceFlow {
    pub fn new(
        client_id: impl Into<String>,
        client_secret: Option<Secret>,
    ) -> Result<Self, String> {
        let client = DeviceFlowClient::new(client_id, client_secret).map_err(|e| e.to_string())?;
        Ok(Self { client })
    }

    /// Configured by `POC_GITHUB_CLIENT_ID` (and optionally
    /// `POC_GITHUB_CLIENT_SECRET` when the OAuth app requires one).
    pub fn from_env() -> Result<Option<Self>, String> {
        let Ok(client_id) = std::env::var("POC_GITHUB_CLIENT_ID") else {
            return Ok(None);
        };
        let client_secret = std::env::var("POC_GITHUB_CLIENT_SECRET")
            .ok()
            .map(Secret::new);
        Self::new(client_id, client_secret).map(Some)
    }
}

impl GithubDeviceFlow for LiveDeviceFlow {
    fn request_code(&self) -> Result<DeviceCode, GithubError> {
        self.client.request_device_code("repo read:user")
    }

    fn poll(&self, device_code: &str) -> Result<PollOutcome, GithubError> {
        self.client.poll_once(device_code)
    }
}
