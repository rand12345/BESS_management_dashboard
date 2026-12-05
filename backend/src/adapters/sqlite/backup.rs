use anyhow::{ensure, Context};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;

pub fn backup(source: &Path, destination: &Path, force: bool) -> anyhow::Result<()> {
    let source_path = source
        .canonicalize()
        .with_context(|| format!("Resolving SQLite history at {}", source.display()))?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let filename = destination
        .file_name()
        .context("Backup path must name a file")?;
    let destination_path = parent.canonicalize()?.join(filename);
    ensure!(
        destination_path != source_path
            && destination.canonicalize().ok().as_ref() != Some(&source_path),
        "Backup destination is the live SQLite history database"
    );
    for suffix in ["-wal", "-shm", "-journal"] {
        ensure!(
            destination_path != sidecar(&source_path, suffix)
                && destination_path != sidecar(source, suffix)
                && sidecar(destination, suffix).symlink_metadata().is_err(),
            "Backup destination conflicts with SQLite sidecar files"
        );
    }
    ensure!(
        force || destination.symlink_metadata().is_err(),
        "{} already exists. Use --force to replace it.",
        destination.display()
    );

    let temporary = NamedTempFile::new_in(parent)?;
    let reader = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    reader.busy_timeout(Duration::from_secs(5))?;
    let mut copy = Connection::open(temporary.path())?;
    // One step holds a consistent read snapshot while the WAL writer can keep writing.
    let result = Backup::new(&reader, &mut copy)?
        .step(-1)
        .context("Copying SQLite history")?;
    ensure!(
        matches!(result, StepResult::Done),
        "SQLite history is busy. Retry the backup."
    );
    // Publish a single file, even when the source database uses WAL.
    let mode: String = copy.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    ensure!(
        mode == "delete",
        "Could not make a standalone SQLite backup"
    );
    copy.close().map_err(|(_, error)| error)?;
    temporary.as_file().sync_all()?;

    if force {
        temporary.persist(destination)
    } else {
        temporary.persist_noclobber(destination)
    }
    .with_context(|| format!("Publishing backup to {}", destination.display()))?;
    Ok(())
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut filename = path.as_os_str().to_owned();
    filename.push(suffix);
    filename.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_up_committed_wal_data_while_a_write_transaction_is_active() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("history.db");
        let destination = dir.path().join("backup.db");
        let mut writer = Connection::open(&source)?;
        writer.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=0;
             CREATE TABLE samples (value INTEGER);
             INSERT INTO samples VALUES (1);",
        )?;
        let writing = writer.transaction()?;
        writing.execute("INSERT INTO samples VALUES (2)", [])?;
        assert!(backup(&source, &source, true).is_err());
        assert!(backup(&source, &sidecar(&source, "-wal"), true).is_err());
        backup(&source, &destination, false)?;
        writing.commit()?;
        assert!(backup(&source, &destination, false).is_err());

        let verify = |expected_count| -> anyhow::Result<()> {
            let copy = Connection::open_with_flags(&destination, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let integrity: String =
                copy.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
            assert_eq!(integrity, "ok");
            let count: i64 =
                copy.query_row("SELECT count(*) FROM samples", [], |row| row.get(0))?;
            assert_eq!(count, expected_count);
            assert!(!sidecar(&destination, "-wal").exists());
            Ok(())
        };
        verify(1)?;
        backup(&source, &destination, true)?;
        verify(2)
    }
}
