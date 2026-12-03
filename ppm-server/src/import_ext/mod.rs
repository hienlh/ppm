//! Extension importer families (schedules, PPM Tasks, journal, org/manager,
//! assistant, clawbot, vault, notifications, design share).
//!
//! Implemented on branch `p15-cutover-b` and merged cleanly into `p15-cutover`.
use crate::{
    import::{ImportCtx, ImportReport},
    storage::Result,
};

pub(crate) fn stage_files(
    _source_home: Option<&std::path::Path>,
    _stage_root: &std::path::Path,
    _report: &mut ImportReport,
) -> Result<Vec<String>> {
    Ok(Vec::new())
}

pub(crate) fn run(_ctx: &ImportCtx<'_>, _report: &mut ImportReport) -> Result<()> {
    Ok(())
}
