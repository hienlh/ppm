use rusqlite::Connection;
use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

pub fn data_home() -> Result<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is required")?).canonicalize()?;
    let path = env::var_os("PPM_RS_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".ppm-rs"));
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || path == home
        || path == Path::new("/")
    {
        return Err("choose an absolute, dedicated PPM_RS_HOME".into());
    }
    for p in path.ancestors() {
        if p.file_name().is_some_and(|part| part == ".ppm")
            || fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())
        {
            return Err("live and symlinked data paths are forbidden".into());
        }
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)?;
    Ok(path)
}

pub fn open(home: &Path) -> Result<Connection> {
    open_known(home,None)
}
pub fn open_known(home:&Path,known:Option<(u64,u64)>)->Result<Connection>{
    let path = home.join("ppm-rs.db");
    for name in [
        "ppm-rs.db",
        "ppm-rs.db-wal",
        "ppm-rs.db-shm",
        "ppm-rs.db-journal",
    ] {
        match fs::symlink_metadata(home.join(name)) {
            Ok(m) if !m.is_file() || (m.nlink() != 1 && !(name=="ppm-rs.db" && known==Some((m.dev(),m.ino())))) => return Err("unsafe database file".into()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
    }
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS projects(name TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, sort_order INTEGER NOT NULL, image TEXT, filters TEXT);
        CREATE TABLE IF NOT EXISTS project_settings(name TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE ON UPDATE CASCADE, extra TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS workspace(project TEXT PRIMARY KEY REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE, layout TEXT NOT NULL, updated TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS managed_accounts(
            provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL,
            credentials TEXT NOT NULL, PRIMARY KEY(provider,id)
        );
        CREATE TABLE IF NOT EXISTS managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS managed_usage_account ON managed_usage(account_id, id);
        CREATE TABLE IF NOT EXISTS managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
        CREATE TABLE IF NOT EXISTS project_tags(id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE, name TEXT NOT NULL, color TEXT NOT NULL, position INTEGER NOT NULL, UNIQUE(project,name));
        CREATE TABLE IF NOT EXISTS spec_session_bindings(session_id TEXT PRIMARY KEY,project TEXT NOT NULL REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,slug TEXT NOT NULL,task_id TEXT);
        CREATE TABLE IF NOT EXISTS chat_spawns(child TEXT PRIMARY KEY,parent TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS collab_directions(sender TEXT NOT NULL,target TEXT NOT NULL,asked_at INTEGER,approved_mode TEXT,PRIMARY KEY(sender,target));
        CREATE TABLE IF NOT EXISTS collab_create_grants(session TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE);
        CREATE TABLE IF NOT EXISTS collab_budget(first TEXT NOT NULL,second TEXT NOT NULL,used INTEGER NOT NULL DEFAULT 0,extra INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(first,second));
        CREATE TABLE IF NOT EXISTS chat_pairs(first TEXT NOT NULL,second TEXT NOT NULL,last_at INTEGER NOT NULL,CHECK(first<second),PRIMARY KEY(first,second));
        CREATE TABLE IF NOT EXISTS chat_drafts(project_path TEXT NOT NULL,session_id TEXT NOT NULL,content TEXT NOT NULL,attachments TEXT NOT NULL,voice TEXT,updated_at TEXT NOT NULL,PRIMARY KEY(project_path,session_id));
        CREATE TABLE IF NOT EXISTS slash_recents(project TEXT NOT NULL,name TEXT NOT NULL,used INTEGER NOT NULL,PRIMARY KEY(project,name));
        CREATE TABLE IF NOT EXISTS codex_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,thread_id TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS antigravity_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,acp_id TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS cursor_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,cli_id TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS chat_receipts(project TEXT NOT NULL,session TEXT NOT NULL,client_id TEXT NOT NULL,content TEXT NOT NULL,PRIMARY KEY(project,session,client_id));
        CREATE TABLE IF NOT EXISTS chat_recovery_turns(session TEXT NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,turn TEXT NOT NULL,user TEXT NOT NULL,answer TEXT NOT NULL,tools TEXT NOT NULL,UNIQUE(session,turn));
        CREATE TABLE IF NOT EXISTS chat_branches(child TEXT PRIMARY KEY,parent TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS session_designs(session_id TEXT PRIMARY KEY,design_slug TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_sessions(id TEXT PRIMARY KEY,project TEXT REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,title TEXT NOT NULL,created TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS other_chat_providers(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,provider TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_turn_stops(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,stop TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_permission_modes(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,mode TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS claude_started_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE);
        CREATE TABLE IF NOT EXISTS session_bookmarks(session_id TEXT NOT NULL,turn_id TEXT NOT NULL,turn_n INTEGER,label TEXT NOT NULL,created_at TEXT NOT NULL,PRIMARY KEY(session_id,turn_id));
        CREATE TABLE IF NOT EXISTS git_discards(repo TEXT NOT NULL,id TEXT NOT NULL,at INTEGER NOT NULL,entry TEXT NOT NULL,PRIMARY KEY(repo,id));
        CREATE TABLE IF NOT EXISTS git_commit_drafts(repo TEXT PRIMARY KEY,message TEXT NOT NULL,updated TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS extension_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,owner TEXT NOT NULL,bindable INTEGER NOT NULL,binding TEXT NOT NULL,closed INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS extension_toolsets(owner TEXT REFERENCES extension_catalog(id) ON DELETE CASCADE,id TEXT NOT NULL,definition TEXT NOT NULL,handle TEXT,generation TEXT,PRIMARY KEY(owner,id));
        CREATE TABLE IF NOT EXISTS extension_state(id TEXT NOT NULL REFERENCES extension_catalog(id) ON DELETE CASCADE, scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT,PRIMARY KEY(id,scope,key));
        CREATE TABLE IF NOT EXISTS extension_catalog(id TEXT PRIMARY KEY,folder TEXT NOT NULL,manifest TEXT NOT NULL,enabled INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS journal_runs(day TEXT PRIMARY KEY,ran_at INTEGER NOT NULL,projects INTEGER NOT NULL,error TEXT);
        CREATE TABLE IF NOT EXISTS journal_pages(project TEXT NOT NULL,day TEXT NOT NULL,body TEXT NOT NULL,revision INTEGER NOT NULL,updated INTEGER NOT NULL,actor TEXT NOT NULL,PRIMARY KEY(project,day));
        CREATE TABLE IF NOT EXISTS journal_history(id INTEGER PRIMARY KEY,project TEXT NOT NULL,day TEXT NOT NULL,previous TEXT NOT NULL,revision INTEGER NOT NULL,at INTEGER NOT NULL,actor TEXT NOT NULL,kind TEXT NOT NULL,undo_of INTEGER,undone_by INTEGER);
        CREATE INDEX IF NOT EXISTS journal_history_page ON journal_history(project,day,id);
        CREATE TABLE IF NOT EXISTS auth(token TEXT NOT NULL);
        INSERT INTO auth SELECT lower(hex(randomblob(32))) WHERE NOT EXISTS(SELECT 1 FROM auth);")?;
    if !db.prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name='color'")?.exists([])? {
        db.execute_batch("ALTER TABLE projects ADD COLUMN color TEXT;")?;
    }
    crate::basic::schema::ensure(&db)?;
    if db.query_row("SELECT [notnull] FROM pragma_table_info('chat_sessions') WHERE name='project'", [], |r| r.get::<_,bool>(0))? {
        // Preserve dependent tables and the schedules delete trigger while replacing the parent.
        db.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA legacy_alter_table=ON; BEGIN IMMEDIATE")?;
        let objects = db.prepare("SELECT sql FROM sqlite_schema WHERE tbl_name='chat_sessions' AND type IN ('trigger','index') AND sql IS NOT NULL")?
            .query_map([], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        db.execute_batch("CREATE TABLE chat_sessions_new(id TEXT PRIMARY KEY,project TEXT REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,title TEXT NOT NULL,created TEXT NOT NULL);
            INSERT INTO chat_sessions_new SELECT id,project,title,created FROM chat_sessions;
            DROP TABLE chat_sessions;
            ALTER TABLE chat_sessions_new RENAME TO chat_sessions")?;
        for sql in objects { db.execute_batch(&sql)?; }
        db.execute_batch("COMMIT; PRAGMA legacy_alter_table=OFF; PRAGMA foreign_keys=ON")?;
    }
    db.execute_batch(include_str!("org/schema.sql"))?;
    db.execute_batch(include_str!("assistant/schema.sql"))?;
    db.execute_batch(include_str!("vault/schema.sql"))?;
    db.execute_batch(include_str!("proxy/schema.sql"))?;
    db.execute_batch(include_str!("jira/schema.sql"))?;
    if known.is_none() {
        db.execute_batch(include_str!("tasks/schema.sql"))?;
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('manager_chats') WHERE name='approves')", [], |r| r.get::<_,bool>(0))? {
            db.execute("ALTER TABLE manager_chats ADD COLUMN approves INTEGER NOT NULL DEFAULT 0", [])?;
        }
        db.execute_batch(include_str!("group_chat/schema.sql"))?;
        db.execute_batch(include_str!("schedules/schema.sql"))?;
    }
    Ok(db)
}
