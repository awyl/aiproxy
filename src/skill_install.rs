use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

use crate::skills::SkillsError;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallRecipe {
    package: String,
    version: String,
    integrity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<LocalMcp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalMcp {
    bin: String,
    args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedInstall {
    pub recipe: InstallRecipe,
    pub sha256: String,
}

impl InstallRecipe {
    pub(crate) fn approve(self) -> Result<ApprovedInstall, SkillsError> {
        let sha256 = self.validated_digest()?;
        Ok(ApprovedInstall {
            recipe: self,
            sha256,
        })
    }

    pub(crate) fn validated_digest(&self) -> Result<String, SkillsError> {
        static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\A(@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*\z").unwrap()
        });
        static VERSION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*)?(\+[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*)?\z").unwrap()
        });
        static BIN: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\A[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}\z").unwrap());
        let digest = self
            .integrity
            .strip_prefix("sha512-")
            .filter(|s| s.len() == 88)
            .and_then(|s| STANDARD.decode(s).ok());
        if self.package.len() > 214
            || !PACKAGE.is_match(&self.package)
            || self.version.len() > 128
            || !VERSION.is_match(&self.version)
            || !digest.is_some_and(|d| d.len() == 64)
            || self.mcp.as_ref().is_some_and(|m| {
                !BIN.is_match(&m.bin)
                    || m.args.len() > 32
                    || m.args
                        .iter()
                        .any(|a| a.len() > 1024 || a.chars().any(char::is_control))
            })
        {
            return Err(SkillsError::Invalid("invalid Pi install recipe"));
        }
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(self).expect("recipe serializes"))
        ))
    }
}
