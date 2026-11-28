//! Three-level memory (User General, Siloed Project, Incognito) with user-only extraction (M2).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    UserGeneral,
    ProjectSiloed,
}
