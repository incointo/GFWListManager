use crate::store::{MAPPING_FILE, RULES_FILE};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) struct HotPaths {
    pub source: PathBuf,
    pub mapping: PathBuf,
}

impl HotPaths {
    pub(crate) fn new(app_data: &Path, generation: Uuid) -> Self {
        let directory = app_data
            .join("v2rayn-hot-reload")
            .join(generation.simple().to_string());
        Self {
            source: directory.join(RULES_FILE),
            mapping: directory.join(MAPPING_FILE),
        }
    }
}
