use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    #[serde(rename = "request")]
    pub action: Action,
}

impl Request {
    pub fn new(action: Action) -> Self {
        Self {
            version: VERSION,
            action,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Status {},
    Stop {},
    Profiles {},
    Inventory {
        repository: Option<PathBuf>,
    },
    TierInventory {
        tier: Option<crate::resolution::registry::Tier>,
    },
    Storage {
        development_root: Option<PathBuf>,
        testing_root: Option<PathBuf>,
    },
    ConfigureStorage {
        development_root: Option<PathBuf>,
        testing_root: Option<PathBuf>,
        managed_root: Option<PathBuf>,
        existing_root: Option<PathBuf>,
    },
    Workspace {
        root: PathBuf,
        #[serde(default)]
        repositories: Vec<PathBuf>,
        #[serde(default)]
        preview: bool,
        #[serde(default)]
        offline: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<WorkspacePage>,
    },
    WorkspaceSubmit {
        root: PathBuf,
        #[serde(default)]
        repositories: Vec<PathBuf>,
        preview: String,
        #[serde(default)]
        offline: bool,
    },
    WorkspaceJobs {
        fingerprint: String,
        #[serde(default)]
        after: u64,
    },
    Resolve {
        repository: PathBuf,
        #[serde(default)]
        revision: Option<String>,
        #[serde(default)]
        verification: bool,
        #[serde(default)]
        additional_tools: Vec<String>,
    },
    Preview {
        profile: Profile,
        operation: Operation,
        #[serde(default)]
        offline: bool,
    },
    Submit {
        profile: Profile,
        operation: Operation,
        preview: String,
        #[serde(default)]
        offline: bool,
        #[serde(default)]
        allow_installer: bool,
    },
    Jobs {},
    Job {
        id: u64,
    },
    Logs {
        id: u64,
    },
    Cancel {
        id: u64,
    },
    Recover {
        id: u64,
        preview: String,
        #[serde(default)]
        allow_installer: bool,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePage {
    pub section: WorkspaceSection,
    #[serde(default)]
    pub offset: usize,
    pub fingerprint: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceSection {
    Repositories,
    Skipped,
    ToolGroups,
}

impl WorkspaceSection {
    pub(crate) fn field(&self) -> &'static str {
        match self {
            Self::Repositories => "repositories",
            Self::Skipped => "skipped",
            Self::ToolGroups => "tool_groups",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub repository: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verification: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_tools: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Setup,
    Install,
    Update,
    Repair,
    Verify,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub version: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

impl Reply {
    pub fn success(result: Value) -> Self {
        Self {
            version: VERSION,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(code: &str, message: impl Into<String>) -> Self {
        Self {
            version: VERSION,
            ok: false,
            result: None,
            error: Some(Failure {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
}
