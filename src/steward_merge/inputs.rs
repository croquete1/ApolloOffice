//! Dispatch merge inputs without falling back from an authorized private
//! operation to the ambient CLI. The legacy transport retains its gates.
use super::{
    all_checks, apip_unique, ghj, has_required_status_checks, merge, review_threads_resolved, Ax,
    MergeMode, Value,
};
use crate::repository::Grant;
use serde_json::json;

pub(super) struct Reads<'a> {
    pub(super) private: Option<merge::Candidate<'a>>,
    pub(super) repo: &'a str,
    pub(super) number: i64,
    pub(super) listed: &'a Value,
}

impl Reads<'_> {
    pub(super) async fn pull(&mut self, timeout: u64) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            let row = client.pull().await?;
            if !client.matches_listing(self.listed) {
                return Err("Private merge listing changed".into());
            }
            return Ok(row);
        }
        ghj(
            &["api", &format!("repos/{}/pulls/{}", self.repo, self.number)],
            timeout,
        )
        .await
    }

    pub(super) async fn eligible(&mut self, grant: &Grant, base: &str) -> Result<bool, String> {
        if let Some(client) = &mut self.private {
            return Ok(client.default_branch().await? == base);
        }
        let metadata = ghj(&["api", &format!("repos/{}", self.repo)], 40).await?;
        Ok(grant.repository(&metadata)
            && metadata["default_branch"] == base
            && metadata["archived"] == false
            && metadata["disabled"] == false)
    }

    pub(super) async fn branch(&mut self, base: &str) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            return client.branch().await;
        }
        ghj(
            &["api", &format!("repos/{}/branches/{base}", self.repo)],
            40,
        )
        .await
    }

    pub(super) async fn login(&self, a: &Ax) -> Result<String, String> {
        if let Some(client) = &self.private {
            return client.login();
        }
        Ok(crate::gh::login(a).await)
    }

    pub(super) async fn files(&mut self) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            return client.files().await;
        }
        ghj(
            &[
                "api",
                &format!(
                    "repos/{}/pulls/{}/files?per_page=100",
                    self.repo, self.number
                ),
            ],
            45,
        )
        .await
    }

    pub(super) async fn checks(&mut self, head: &str) -> Result<(Value, Value), String> {
        if let Some(client) = &mut self.private {
            return client.checks().await;
        }
        all_checks(self.repo, head).await
    }

    pub(super) async fn reviews(&mut self) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            return client.reviews().await;
        }
        Ok(json!(
            apip_unique(&format!(
                "repos/{}/pulls/{}/reviews?per_page=100",
                self.repo, self.number
            ))
            .await?
        ))
    }

    pub(super) async fn threads_resolved(&mut self) -> Result<bool, String> {
        if let Some(client) = &mut self.private {
            client.threads(self.listed).await?;
            return Ok(true);
        }
        review_threads_resolved(self.repo, self.number).await
    }

    pub(super) async fn commit(&mut self, head: &str) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            return client.commit().await;
        }
        ghj(
            &["api", &format!("repos/{}/git/commits/{head}", self.repo)],
            45,
        )
        .await
    }

    pub(super) async fn ancestry(&mut self, base_sha: &str, head: &str) -> Result<Value, String> {
        if let Some(client) = &mut self.private {
            return client.ancestry().await;
        }
        ghj(
            &[
                "api",
                &format!("repos/{}/compare/{base_sha}...{head}", self.repo),
            ],
            45,
        )
        .await
    }

    pub(super) async fn mode(
        &mut self,
        base: &str,
        branch: &Value,
        local_enabled: bool,
    ) -> Result<(MergeMode, Option<Value>), String> {
        if branch["protected"] == true {
            let rules = if let Some(client) = &mut self.private {
                client.protection().await?
            } else {
                ghj(
                    &[
                        "api",
                        &format!("repos/{}/branches/{base}/protection", self.repo),
                    ],
                    40,
                )
                .await?
            };
            let mode = if has_required_status_checks(&rules) {
                MergeMode::Protected
            } else {
                MergeMode::Blocked
            };
            return Ok((mode, Some(rules)));
        }
        // Só aceitar a ausência EXPLÍCITA de proteção, e nunca um 403/valor omitido.
        let mode = if branch["protected"] == false && local_enabled {
            MergeMode::Local
        } else {
            MergeMode::Blocked
        };
        Ok((mode, None))
    }
}
