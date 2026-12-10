//! Git credential-helper bridge to the broker.
//!
//! Git invokes this with `get`, `store`, or `erase` plus key/value lines on
//! stdin. Only `get` issues a short-lived lease, and only for the exact broker
//! Git URL. The lease is opaque to GitHub and carries no student credential.

use crate::broker_client::BrokerClient;
use poc_adapters::secrets::CredentialStore;
use poc_core::ids::{ProjectId, StudentId};
use poc_storage::Storage;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialContext {
    pub operator_id: String,
    pub student_id: StudentId,
    pub project_id: ProjectId,
    pub repository: String,
    pub repository_id: String,
    pub owner_account_id: String,
    pub write: bool,
}

/// Parses Git's credential-helper key/value input.
pub fn parse_input(input: &str) -> HashMap<String, String> {
    input
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn applies_to(input: &str, url: &reqwest::Url) -> bool {
    let fields = parse_input(input);
    let Some(host) = url.host_str() else {
        return false;
    };
    let authority = url
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    fields.get("protocol").map(String::as_str) == Some(url.scheme())
        && fields.get("host").map(String::as_str) == Some(authority.as_str())
        && fields.get("path").map(String::as_str) == Some(url.path().trim_start_matches('/'))
        && fields
            .get("username")
            .is_none_or(|username| username == "rivet")
}

pub async fn run(
    action: &str,
    storage: &Storage,
    credentials: &dyn CredentialStore,
    context: &CredentialContext,
    input: &str,
) -> Result<Option<String>, String> {
    match action {
        "get" => {
            let client = BrokerClient::from_config(storage, credentials, &context.operator_id)
                .map_err(|error| error.to_string())?;
            let url = client
                .git_url(&context.repository)
                .map_err(|error| error.to_string())?;
            if !applies_to(input, &url) {
                return Ok(None);
            }
            let lease = client
                .create_git_lease(
                    context.student_id.as_str(),
                    context.project_id.as_str(),
                    &context.repository,
                    &context.repository_id,
                    &context.owner_account_id,
                    context.write,
                )
                .await
                .map_err(|error| error.to_string())?;
            Ok(Some(format!(
                "username=rivet\npassword={}\n",
                lease.expose()
            )))
        }
        // Git asks helpers to persist credentials; this helper deliberately
        // does not, and `erase` only matters for helpers that do.
        "store" | "erase" => Ok(None),
        other => Err(format!("unsupported credential action: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poc_adapters::MemoryCredentialStore;

    fn storage() -> Storage {
        let storage = Storage::open_in_memory().unwrap();
        storage.migrate().unwrap();
        storage
    }

    fn context() -> CredentialContext {
        CredentialContext {
            operator_id: "operator-a".to_string(),
            student_id: StudentId::new("student-1").unwrap(),
            project_id: ProjectId::new("proj-1").unwrap(),
            repository: "student-1/repo".to_string(),
            repository_id: "12345".to_string(),
            owner_account_id: "424242".to_string(),
            write: false,
        }
    }

    #[test]
    fn git_protocol_input_is_parsed_and_host_checked() {
        let url =
            reqwest::Url::parse("https://broker.example:8790/v2/git/student-1/repo.git").unwrap();
        let input = "protocol=https\nhost=broker.example:8790\npath=v2/git/student-1/repo.git\n\n";
        assert_eq!(
            parse_input(input).get("host").unwrap(),
            "broker.example:8790"
        );
        assert!(applies_to(input, &url));
        assert!(!applies_to(
            &input.replace("broker.example", "github.com"),
            &url
        ));
        assert!(!applies_to(&input.replace("repo.git", "other.git"), &url));
        assert!(!applies_to(&input.replace("https", "http"), &url));
        assert!(!applies_to(
            "protocol=https\nhost=broker.example:8790\n",
            &url
        ));
    }

    #[tokio::test]
    async fn store_and_erase_are_no_ops() {
        let storage = storage();
        let credentials = MemoryCredentialStore::new();
        assert_eq!(
            run("store", &storage, &credentials, &context(), "")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            run("erase", &storage, &credentials, &context(), "")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn missing_broker_configuration_fails_without_leaking_anything() {
        let storage = storage();
        let credentials = MemoryCredentialStore::new();
        let error = run(
            "get",
            &storage,
            &credentials,
            &context(),
            "protocol=https\nhost=github.com\n",
        )
        .await
        .unwrap_err();
        assert!(error.contains("broker"));
        assert!(!error.contains("password"));
    }
}
