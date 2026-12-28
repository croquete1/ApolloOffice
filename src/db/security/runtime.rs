//! Inventory the SQLite linked into this process using a fresh, memory-only
//! connection. Nothing in the data directory is opened or initialized here.
use super::{configure, SOURCE_ID, VERSION, VERSION_NUMBER};
use anyhow::{ensure, Result};
use rusqlite::{config::DbConfig::*, Connection};
use serde::{Deserialize, Serialize};

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    scope: String,
    source_id: String,
    version: String,
    version_number: i32,
    defensive: bool,
    trusted_schema: bool,
    writable_schema: bool,
    double_quoted_dml: bool,
    double_quoted_ddl: bool,
    attach_create: bool,
    attach_write: bool,
    secure_delete: bool,
    omit_load_extension: bool,
    fts_modules: i64,
    load_extension_functions: i64,
    json_triggers_ok: bool,
    quick_check_ok: bool,
}

pub(crate) fn inspect() -> Result<Observation> {
    let c = Connection::open_in_memory()?;
    prepare(&c)?;
    let result = observe(&c)?;
    c.close().map_err(|(_, error)| error)?;
    Ok(result)
}

fn prepare(c: &Connection) -> Result<()> {
    configure(c)?;
    c.execute_batch(
        "pragma temp_store=memory;
        create table probe(id integer primary key, v text check(json_valid(v)));
        create trigger set_ready after insert on probe begin
          update probe set v=json_set(new.v,'$.ready',1) where id=new.id;
        end;
        insert into probe(v) values('{}');",
    )?;
    Ok(())
}

fn observe(c: &Connection) -> Result<Observation> {
    let temp_store: i32 = c.query_row("pragma temp_store", [], |row| row.get(0))?;
    ensure!(
        temp_store == 2,
        "SQLite requires memory-only temporary storage for inspection"
    );
    let (version, source_id, omit_load_extension, fts_modules, load_extension_functions) = c
        .query_row(
            "select sqlite_version(), sqlite_source_id(),
            sqlite_compileoption_used('OMIT_LOAD_EXTENSION'),
            (select count(*) from pragma_module_list where lower(name) glob 'fts*'),
            (select count(*) from pragma_function_list where lower(name)='load_extension')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let result = Observation {
        scope: "memory_only".into(),
        version,
        source_id,
        version_number: rusqlite::version_number(),
        defensive: c.db_config(SQLITE_DBCONFIG_DEFENSIVE)?,
        trusted_schema: c.db_config(SQLITE_DBCONFIG_TRUSTED_SCHEMA)?,
        writable_schema: c.db_config(SQLITE_DBCONFIG_WRITABLE_SCHEMA)?,
        double_quoted_dml: c.db_config(SQLITE_DBCONFIG_DQS_DML)?,
        double_quoted_ddl: c.db_config(SQLITE_DBCONFIG_DQS_DDL)?,
        attach_create: c.db_config(SQLITE_DBCONFIG_ENABLE_ATTACH_CREATE)?,
        attach_write: c.db_config(SQLITE_DBCONFIG_ENABLE_ATTACH_WRITE)?,
        secure_delete: c.query_row("pragma secure_delete", [], |r| r.get::<_, i64>(0))? == 1,
        omit_load_extension,
        fts_modules,
        load_extension_functions,
        json_triggers_ok: c.query_row(
            "select count(*)=1 and min(json_extract(v,'$.ready'))=1 from probe",
            [],
            |r| r.get(0),
        )?,
        quick_check_ok: c.query_row(
            "select count(*)=1 and min(quick_check)='ok' from pragma_quick_check",
            [],
            |r| r.get(0),
        )?,
    };
    result.verify()?;
    Ok(result)
}

impl Observation {
    fn verify(&self) -> Result<()> {
        ensure!(
            self.scope == "memory_only"
                && self.source_id == SOURCE_ID
                && self.version == VERSION
                && self.version_number == VERSION_NUMBER
                && self.defensive
                && !self.trusted_schema
                && !self.writable_schema
                && !self.double_quoted_dml
                && !self.double_quoted_ddl
                && !self.attach_create
                && !self.attach_write
                && self.secure_delete
                && self.omit_load_extension
                && self.fts_modules == 0
                && self.load_extension_functions == 0
                && self.json_triggers_ok
                && self.quick_check_ok,
            "SQLite runtime policy mismatch"
        );
        Ok(())
    }
}

#[test]
fn inspection_checks_effective_settings_and_behavior() {
    let c = Connection::open_in_memory().unwrap();
    prepare(&c).unwrap();
    let expected = observe(&c).unwrap();
    c.set_db_config(SQLITE_DBCONFIG_TRUSTED_SCHEMA, true)
        .unwrap();
    assert!(observe(&c).is_err());
    configure(&c).unwrap();
    assert_eq!(observe(&c).unwrap(), expected);
    for (change, restore) in [
        ("pragma secure_delete=0", "pragma secure_delete=1"),
        ("pragma temp_store=default", "pragma temp_store=memory"),
        (
            "update probe set v='{}'",
            "delete from probe; insert into probe(v) values('{}')",
        ),
    ] {
        c.execute_batch(change).unwrap();
        assert!(observe(&c).is_err(), "{change}");
        c.execute_batch(restore).unwrap();
        assert_eq!(observe(&c).unwrap(), expected);
    }
}
