//! The current head's checks and actionable feedback, in one read through gh.

use serde::Deserialize;
use serde_json::Value;

use crate::{Gh, GhError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullReport {
    pub number: u64,
    pub url: String,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub head: String,
    pub oid: String,
    pub base: String,
    pub mergeable: String,
    pub decision: Option<String>,
    pub requested: Vec<String>,
    pub checks: usize,
    pub pending: usize,
    pub failed: Vec<Failure>,
    /// The rollup covers checks outside the first page too.
    pub check_state: Option<String>,
    pub feedback: Vec<String>,
    pub more_threads: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub name: String,
    pub result: String,
    pub url: Option<String>,
}

impl PullReport {
    #[must_use]
    pub fn failing(&self) -> bool {
        !self.failed.is_empty() || matches!(self.check_state.as_deref(), Some("FAILURE" | "ERROR"))
    }

    #[must_use]
    pub fn running(&self) -> bool {
        self.pending > 0 || matches!(self.check_state.as_deref(), Some("PENDING" | "EXPECTED"))
    }

    #[must_use]
    pub fn needs_review_work(&self) -> bool {
        !self.feedback.is_empty() || self.decision.as_deref() == Some("CHANGES_REQUESTED")
    }
}

#[derive(Deserialize)]
struct Response {
    data: Data,
}
#[derive(Deserialize)]
struct Data {
    repository: Repository,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_request: Pull,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    number: u64,
    url: String,
    title: String,
    state: String,
    is_draft: bool,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    mergeable: String,
    review_decision: Option<String>,
    review_requests: Value,
    commits: Value,
    latest_reviews: Value,
    review_threads: Value,
}

fn nodes(connection: &Value) -> &[Value] {
    connection["nodes"].as_array().map_or(&[], Vec::as_slice)
}

fn comment(c: &Value) -> String {
    let author = c["author"]["login"].as_str().unwrap_or("deleted");
    let body = c["body"].as_str().unwrap_or("").trim();
    let url = c["url"].as_str().unwrap_or("");
    format!(
        "@{author} {url}\n{}",
        body.chars().take(1600).collect::<String>()
    )
}

impl From<Pull> for PullReport {
    fn from(p: Pull) -> Self {
        let rollup = &p.commits["nodes"][0]["commit"]["statusCheckRollup"];
        let contexts = &rollup["contexts"];
        let mut pending = 0;
        let mut failed = Vec::new();
        for c in nodes(contexts) {
            // Both Checks API runs and legacy commit statuses contribute.
            let result = c["conclusion"].as_str().or_else(|| c["state"].as_str());
            match result {
                Some("SUCCESS" | "SKIPPED" | "NEUTRAL") => {}
                None | Some("EXPECTED" | "PENDING") => pending += 1,
                Some(result) => failed.push(Failure {
                    name: c["name"]
                        .as_str()
                        .or_else(|| c["context"].as_str())
                        .unwrap_or("Check")
                        .into(),
                    result: result.into(),
                    url: c["detailsUrl"]
                        .as_str()
                        .or_else(|| c["targetUrl"].as_str())
                        .map(str::to_owned),
                }),
            }
        }
        let requested = nodes(&p.review_requests)
            .iter()
            .map(|node| {
                let r = &node["requestedReviewer"];
                r["login"]
                    .as_str()
                    .or_else(|| r["slug"].as_str())
                    .unwrap_or("an unnamed reviewer")
                    .to_owned()
            })
            .collect();
        let mut feedback = Vec::new();
        for t in nodes(&p.review_threads) {
            if t["isResolved"] != false || t["isOutdated"] != false {
                continue;
            }
            let path = t["path"].as_str().unwrap_or("File");
            let line = t["line"]
                .as_u64()
                .map(|n| format!(":{n}"))
                .unwrap_or_default();
            let notes = nodes(&t["comments"])
                .iter()
                .map(comment)
                .collect::<Vec<_>>();
            if !notes.is_empty() {
                feedback.push(format!("{path}{line}\n{}", notes.join("\n")));
            }
        }
        for r in nodes(&p.latest_reviews) {
            if matches!(r["state"].as_str(), Some("CHANGES_REQUESTED" | "COMMENTED"))
                && r["body"].as_str().is_some_and(|s| !s.trim().is_empty())
            {
                feedback.push(comment(r));
            }
        }
        Self {
            number: p.number,
            url: p.url,
            title: p.title,
            state: p.state,
            draft: p.is_draft,
            head: p.head_ref_name,
            oid: p.head_ref_oid,
            base: p.base_ref_name,
            mergeable: p.mergeable,
            decision: p.review_decision,
            requested,
            checks: contexts["totalCount"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or_default(),
            pending,
            failed,
            check_state: rollup["state"].as_str().map(str::to_owned),
            feedback,
            more_threads: p.review_threads["totalCount"]
                .as_u64()
                .is_some_and(|n| n > 50),
        }
    }
}

impl Gh {
    /// Read a PR in this checkout's repository, including inline review
    /// threads. Never use an agent-supplied URL to select a GraphQL host.
    pub async fn pull_report(&self, selector: &str) -> Result<PullReport, GhError> {
        let reference = selector.trim().trim_end_matches('/');
        let expected = reference.split(['?', '#']).next().unwrap_or_default();
        let number = if let Ok(n) = reference.trim_start_matches('#').parse::<u64>() {
            n
        } else if reference.contains("://") {
            expected
                .rsplit_once("/pull/")
                .and_then(|(_, n)| n.split('/').next()?.parse().ok())
                .ok_or(GhError::WrongPull)?
        } else {
            self.pr(reference).await?.number
        };
        let response: Response = self
            .json(&[
                "api",
                "graphql",
                "-F",
                "owner={owner}",
                "-F",
                "name={repo}",
                "-F",
                &format!("number={number}"),
                "-f",
                concat!("query=", include_str!("pull.graphql")),
            ])
            .await?;
        let pr = response.data.repository.pull_request;
        if pr.number != number
            || (reference.contains("://")
                && !expected.trim_end_matches('/').eq_ignore_ascii_case(&pr.url))
        {
            return Err(GhError::WrongPull);
        }
        Ok(pr.into())
    }
}
