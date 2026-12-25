//! GitHub.com source references. Names and issue numbers locate an issue but
//! only the pair of database IDs identifies it across renames.

pub mod dispatch;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Repository {
    pub repository_id: String,
    pub full_name: String,
    pub private: bool,
}

/// An explicit choice by a local operator. Repository names may change, IDs
/// may not. No mapping is inferred from a remote URL or the current directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Project {
    pub home_id: String,
    pub repository: Repository,
    pub parent_id: String,
    pub code_dir: String,
    pub enabled: bool,
    pub revision: String,
}

impl Project {
    pub fn matches(&self, source: &IssueSource) -> bool {
        self.repository.repository_id == source.repository_id
            && self.repository.private == source.private
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueRef {
    pub repository: String,
    pub number: u64,
}

/// Persistable metadata only. The content hash covers the UTF-8 JSON array
/// [title, body] without whitespace. GitHub's null body is an empty string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueSource {
    pub repository_id: String,
    pub issue_id: String,
    pub repository: String,
    pub number: u64,
    pub open: bool,
    pub ready: bool,
    pub private: bool,
    pub content_hash: String,
}

fn positive_decimal(value: &str) -> Result<u64, String> {
    if !value.starts_with('0') && value.bytes().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = value.parse() {
            return Ok(n);
        }
    }
    Err("expected a positive decimal GitHub ID or issue number".into())
}

pub fn validate_repository(full_name: &str) -> Result<(), String> {
    let (owner, repo) = full_name.split_once('/').ok_or("expected owner/repo")?;
    if !(1..=39).contains(&owner.len())
        || owner.starts_with('-')
        || owner.ends_with('-')
        || owner.contains("--")
        || !owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || !(1..=100).contains(&repo.len())
        || matches!(repo, "." | "..")
        || !repo
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("invalid GitHub repository name".into());
    }
    Ok(())
}

pub fn parse_issue_ref(input: &str) -> Result<IssueRef, String> {
    let (repository, number) = match input.strip_prefix("https://github.com/") {
        Some(path) => path.rsplit_once("/issues/"),
        None => input.split_once('#'),
    }
    .ok_or("expected a GitHub.com issue URL or owner/repo#number")?;
    validate_repository(repository)?;
    Ok(IssueRef {
        repository: repository.to_owned(),
        number: positive_decimal(number)?,
    })
}

impl Repository {
    pub fn validate(&self) -> Result<(), String> {
        positive_decimal(&self.repository_id)?;
        validate_repository(&self.full_name)
    }
}

fn validate_location(repository: &str, number: u64) -> Result<(), String> {
    if number == 0 {
        return Err("expected a positive issue number".into());
    }
    validate_repository(repository)
}

impl IssueRef {
    pub fn validate(&self) -> Result<(), String> {
        validate_location(&self.repository, self.number)
    }
}

impl IssueSource {
    /// A remote title, body or command is never a default instruction.
    pub fn ticket_title(&self) -> String {
        if self.private {
            "GitHub · 私有工单".into()
        } else {
            format!("GitHub · {}#{}", self.repository, self.number)
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        positive_decimal(&self.repository_id)?;
        positive_decimal(&self.issue_id)?;
        validate_location(&self.repository, self.number)?;
        if self.content_hash.len() != 64
            || !self
                .content_hash
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err("invalid GitHub issue content hash".into());
        }
        Ok(())
    }

    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/issues/{}",
            self.repository, self.number
        )
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        self.repository_id == other.repository_id && self.issue_id == other.issue_id
    }

    /// The readiness label matters only for entry points that depend on it.
    /// Matching revisions alone never grant permission to run.
    pub fn same_revision(&self, other: &Self, require_ready: bool) -> bool {
        self.same_identity(other)
            && self.content_hash == other.content_hash
            && self.open == other.open
            && self.private == other.private
            && (!require_ready || self.ready == other.ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_both_forms_without_interpreting_arbitrary_urls() {
        let reference = parse_issue_ref("a-b/.github#42").unwrap();
        assert_eq!(
            parse_issue_ref("https://github.com/a-b/.github/issues/42").unwrap(),
            reference
        );
        assert_eq!(reference.number, 42);
        for input in [
            "https://github.com.evil/a/r/issues/1",
            "https://github.com@evil/a/r/issues/1",
            "https://github.com:443/a/r/issues/1",
            "http://github.com/a/r/issues/1",
            "https://github.com/a/r/pull/1",
            "https://github.com/a/r/issues/1?x",
            "https://github.com/a/r/issues/1#comment",
            "https://github.com/a/r#1",
            "-a/r#1",
            "a/-r/#1",
            "a/../r#1",
            "a/..#1",
            "a/%2e%2e#1",
            "a/$(cmd)#1",
            "a/r#0",
            "a/r#01",
            "a/r#-1",
            "a/r#+1",
            "a/r#1\n",
            "a/r#18446744073709551616",
            "a/r#1#2",
            "a/r#１２",
        ] {
            assert!(parse_issue_ref(input).is_err(), "{input}");
        }
    }

    fn source() -> IssueSource {
        IssueSource {
            repository_id: "9007199254740993".into(),
            issue_id: "2".into(),
            repository: "acme/app".into(),
            number: 42,
            open: true,
            ready: true,
            private: false,
            content_hash: "a0".repeat(32),
        }
    }

    #[test]
    fn validates_external_metadata_and_uses_string_ids() {
        let original = source();
        original.validate().unwrap();
        assert_eq!(original.url(), "https://github.com/acme/app/issues/42");
        let mut json = serde_json::to_value(&original).unwrap();
        assert_eq!(json["repositoryId"], "9007199254740993");
        for (field, bad) in [
            ("repositoryId", "0"),
            ("issueId", "02"),
            ("repository", "a/.."),
            ("contentHash", "abc"),
        ] {
            let mut invalid = json.clone();
            invalid[field] = bad.into();
            assert!(serde_json::from_value::<IssueSource>(invalid)
                .unwrap()
                .validate()
                .is_err());
        }
        json["body"] = "not persisted".into();
        assert!(serde_json::from_value::<IssueSource>(json).is_err());
    }

    #[test]
    fn compares_stable_identity_separately_from_revision() {
        let old = source();
        let mut current = old.clone();
        current.repository = "acme/renamed".into();
        assert!(old.same_revision(&current, true));
        current.ready = false;
        assert!(old.same_revision(&current, false));
        assert!(!old.same_revision(&current, true));
        current.open = false;
        assert!(!old.same_revision(&current, false));
        assert!(old.same_identity(&current));
        current.repository_id = "3".into();
        assert!(!old.same_identity(&current));
    }
}
