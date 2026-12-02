//! Mark the rows that curation dropped as `quality_status = quarantine` in Firestore.
//!
//! Reads reports/new_level_curation.json (written by `curate_new_level_set`).
//! The backend already leaves quarantined rows out, so this is reversible:
//! nothing is deleted, and `--restore` puts the same rows back to `approved`.
//!
//! Only `quality_status` and `quarantine_reason` are written, through a field
//! mask, so the rest of each document is left as it is.
//!
//! --dry-run (default): report what would change, write nothing
//! --execute:           write to Firestore
//! --restore:           set the dropped rows back to `approved` (with --execute)

use firestore::paths;
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, time::Duration};

mod utils;

const REPORT_PATH: &str = "reports/new_level_curation.json";

#[derive(Debug, Deserialize)]
struct CurationReport {
    dataset: String,
    policy: String,
    kept_total: usize,
    dropped: Vec<Dropped>,
}

#[derive(Debug, Deserialize)]
struct Dropped {
    id: String,
    reasons: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct QualityPatch {
    quality_status: String,
    quarantine_reason: Option<String>,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let execute = env::args().any(|arg| arg == "--execute");
    let restore = env::args().any(|arg| arg == "--restore");

    let report: CurationReport = match fs::read_to_string(REPORT_PATH)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
    {
        Ok(report) => report,
        Err(e) => {
            error!("read {} failed: {}", REPORT_PATH, e);
            std::process::exit(1);
        }
    };

    let prefix = format!("{}__", report.dataset);
    if let Some(stray) = report.dropped.iter().find(|row| !row.id.starts_with(&prefix)) {
        error!(
            "id '{}' does not belong to dataset '{}'; refusing to continue",
            stray.id, report.dataset
        );
        std::process::exit(1);
    }

    let target_status = if restore { "approved" } else { "quarantine" };
    let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
    for row in &report.dropped {
        *by_reason.entry(first_reason(row)).or_insert(0) += 1;
    }
    info!(
        "dataset={} policy={} kept={} to_{}={} mode={}",
        report.dataset,
        report.policy,
        report.kept_total,
        target_status,
        report.dropped.len(),
        if execute { "EXECUTE" } else { "DRY-RUN" }
    );
    for (reason, count) in &by_reason {
        info!("  {:5} {}", count, reason);
    }

    if !execute {
        info!("dry-run: nothing written. Re-run with --execute to write Firestore.");
        return;
    }

    let project_id = match env::var("PROJECT_ID") {
        Ok(id) => id,
        Err(_) => {
            error!("PROJECT_ID must be set");
            std::process::exit(1);
        }
    };
    let db = match firestore::FirestoreDb::new(&project_id).await {
        Ok(db) => db,
        Err(e) => {
            error!("FirestoreDb::new failed: {:?}", e);
            std::process::exit(1);
        }
    };

    let mut ok = 0usize;
    let mut failed = Vec::new();
    for row in &report.dropped {
        let patch = QualityPatch {
            quality_status: target_status.to_string(),
            quarantine_reason: (!restore).then(|| row.reasons.join("; ")),
        };
        // A field-masked update fails on a missing document instead of creating a stub.
        match db
            .fluent()
            .update()
            .fields(paths!(QualityPatch::{quality_status, quarantine_reason}))
            .in_col("questions")
            .precondition(firestore::FirestoreWritePrecondition::Exists(true))
            .document_id(&row.id)
            .object(&patch)
            .execute::<QualityPatch>()
            .await
        {
            Ok(_) => ok += 1,
            Err(e) => {
                warn!("update failed id={}: {:?}", row.id, e);
                failed.push(row.id.clone());
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        if (ok + failed.len()) % 500 == 0 {
            info!("progress: {} / {}", ok + failed.len(), report.dropped.len());
        }
    }

    info!("done: ok={} failed={}", ok, failed.len());
    if !failed.is_empty() {
        let path = "reports/new_level_curation_apply_failed.json";
        if let Ok(json) = serde_json::to_string_pretty(&failed) {
            let _ = fs::write(path, json);
        }
        error!("{} rows failed; ids written to {}", failed.len(), path);
        std::process::exit(1);
    }
}

fn first_reason(row: &Dropped) -> String {
    let reason = row.reasons.first().map(String::as_str).unwrap_or("unknown");
    let code = match reason.strip_prefix("sub_question[") {
        Some(rest) => rest.split_once("].").map(|(_, tail)| tail).unwrap_or(reason),
        None => reason,
    };
    code.split(['(', ':']).next().unwrap_or(code).to_string()
}
