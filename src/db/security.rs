use rusqlite::{config::DbConfig::*, Connection, OpenFlags};
use std::path::Path;

pub(crate) mod runtime;

// Keep the runtime requirement aligned with the reviewed bundled source,
// including rebuilds that report the same public version.
const SOURCE_ID: &str =
    "2026-12-07 14:18:39 c63252be05c68d554991a6c822b67595ea358916c16f2c27d1c611000e56a985";
const VERSION: &str = "3.55.0";
const VERSION_NUMBER: i32 = 3_055_000;

// Apply before reading the schema, including the read-only backup and the
// connection held across executable replacement. Cargo invoked from elsewhere
// can miss the workspace config and silently build different SQLite features.
pub(crate) fn configure(c: &Connection) -> anyhow::Result<()> {
    for (flag, expected) in [
        (SQLITE_DBCONFIG_DEFENSIVE, true),
        (SQLITE_DBCONFIG_TRUSTED_SCHEMA, false),
        (SQLITE_DBCONFIG_WRITABLE_SCHEMA, false),
        (SQLITE_DBCONFIG_DQS_DML, false),
        (SQLITE_DBCONFIG_DQS_DDL, false),
        (SQLITE_DBCONFIG_ENABLE_ATTACH_CREATE, false),
        (SQLITE_DBCONFIG_ENABLE_ATTACH_WRITE, false),
    ] {
        anyhow::ensure!(
            c.set_db_config(flag, expected)? == expected && c.db_config(flag)? == expected,
            "required SQLite connection setting unavailable"
        );
    }
    let compiled: bool = c.query_row(
        "select sqlite_version()=?1 and sqlite_source_id()=?2
            and sqlite_compileoption_used('OMIT_LOAD_EXTENSION')
            and sqlite_compileoption_used('DQS=0')
            and sqlite_compileoption_used('SECURE_DELETE')
            and not sqlite_compileoption_used('ENABLE_FTS3')
            and not sqlite_compileoption_used('ENABLE_FTS4')
            and not sqlite_compileoption_used('ENABLE_FTS5')",
        [VERSION, SOURCE_ID],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        rusqlite::version_number() == VERSION_NUMBER && compiled,
        "unsupported SQLite build, rebuild from the repository root with .cargo/config.toml"
    );
    Ok(())
}

pub(crate) fn check_file(meta: &std::fs::Metadata) -> std::io::Result<()> {
    let safe = meta.is_file();
    #[cfg(unix)]
    let safe = {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments and cannot fail.
        safe && meta.nlink() == 1 && meta.uid() == unsafe { libc::geteuid() }
    };
    #[cfg(windows)]
    let safe = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        safe && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    };
    if !safe {
        return Err(std::io::Error::other("invalid service file or ownership"));
    }
    Ok(())
}

pub(crate) fn open(path: &Path, mode: OpenFlags) -> std::io::Result<Connection> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => check_file(&meta)?,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && mode.contains(OpenFlags::SQLITE_OPEN_CREATE) => {}
        Err(e) => return Err(e),
    }
    let c = Connection::open_with_flags(
        path,
        mode | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(std::io::Error::other)?;
    check_file(&std::fs::symlink_metadata(path)?)?;
    configure(&c).map_err(std::io::Error::other)?;
    Ok(c)
}

#[cfg(test)]
mod profile_tests {
    use crate::db::Db;
    use rusqlite::config::DbConfig::*;

    #[test]
    fn embedded_sqlite_has_only_required_capabilities() {
        let db = Db::mem();
        let c = db.0.lock().unwrap();
        assert!(rusqlite::version_number() >= 3_055_000);
        assert!(c.db_config(SQLITE_DBCONFIG_DEFENSIVE).unwrap());
        for flag in [
            SQLITE_DBCONFIG_TRUSTED_SCHEMA,
            SQLITE_DBCONFIG_DQS_DML,
            SQLITE_DBCONFIG_DQS_DDL,
            SQLITE_DBCONFIG_ENABLE_ATTACH_CREATE,
            SQLITE_DBCONFIG_ENABLE_ATTACH_WRITE,
        ] {
            assert!(!c.db_config(flag).unwrap(), "{flag:?}");
        }
        let modules: i64 = c
            .query_row(
                "select count(*) from pragma_module_list where name glob 'fts*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(modules, 0);
        let functions: i64 = c
            .query_row(
                "select count(*) from pragma_function_list where name='load_extension'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(functions, 0);
        assert!(c.prepare("select \"not_a_column\"").is_err());
        assert!(c
            .execute_batch("create virtual table not_allowed using fts5(body)")
            .is_err());
        c.execute_batch(
            "create table policy(id integer primary key, v text check(json_valid(v)));
            create trigger allowed after insert on policy begin
                update policy set v=json_set(new.v,'$.ok',1) where id=new.id;
            end; insert into policy(v) values('{}');",
        )
        .unwrap();
        let valid: i64 = c
            .query_row("select json_extract(v,'$.ok') from policy", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(valid, 1);
    }

    #[test]
    fn backup_and_writer_connections_restrict_file_creation_and_modification() {
        use rusqlite::OpenFlags;
        let dir = std::env::temp_dir().join(format!("apollo-sql-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let _guard = crate::test_support::TempDirGuard::new(dir.clone());
        let live = dir.join("office.db");
        let backup = dir.join("backup.db");
        let extra = dir.join("extra.db");
        let db = Db::open(&live).unwrap();
        let c = db.0.lock().unwrap();
        c.execute_batch("create table marker(value integer); insert into marker values(42);")
            .unwrap();
        c.execute("vacuum into ?1", [backup.to_str().unwrap()])
            .unwrap();
        let writer = super::open(&live, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let check = super::open(&backup, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        for conn in [&*c, &writer, &check] {
            assert!(conn.db_config(SQLITE_DBCONFIG_DEFENSIVE).unwrap());
            assert!(!conn.db_config(SQLITE_DBCONFIG_TRUSTED_SCHEMA).unwrap());
            assert!(conn
                .execute("attach database ?1 as other", [extra.to_str().unwrap()])
                .is_err());
            assert!(!extra.exists());
        }
        writer
            .execute("attach database ?1 as other", [backup.to_str().unwrap()])
            .unwrap();
        assert!(writer.execute("delete from other.marker", []).is_err());
        let value: i64 = check
            .query_row("select value from marker", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, 42);
        #[cfg(target_os = "linux")]
        {
            let alias = dir.join("alias.db");
            std::os::unix::fs::symlink(&backup, &alias).unwrap();
            assert!(super::open(&alias, OpenFlags::SQLITE_OPEN_READ_ONLY).is_err());
        }
    }
}
