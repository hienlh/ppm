//! At most one child per script schedule, ever — the first rule of the bots these replace
//! (`instance-guard.ts`). In this process a second start is refused while a child is alive. Across a
//! restart each child is recorded with its pid and a random token it carries in its environment
//! (`PPM_SCHEDULE_RUN`); before anything starts, `reconcile_leftovers` looks at every recorded child
//! still alive: provably ours → killed and waited for; provably someone else's (pids come round after
//! a reboot) → forgotten; unknowable and still alive after a wait → that schedule is blocked rather
//! than started a second time: zero instances beats two.
use super::process::{ScriptProcess, SpawnOptions};
use crate::{api, Server};
use std::time::Duration;

/// Whether the live process `pid` is a child PPM started with `token`.
#[derive(PartialEq, Debug)]
pub enum Ownership {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Ours,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    NotOurs,
    Unknown,
}

pub fn ownership(pid: u32, token: &str) -> Ownership {
    let marker = format!("PPM_SCHEDULE_RUN={token}");
    #[cfg(target_os = "linux")]
    {
        match std::fs::read(format!("/proc/{pid}/environ")) {
            Ok(env) => {
                if env.split(|b| *b == 0).any(|e| e == marker.as_bytes()) { Ownership::Ours } else { Ownership::NotOurs }
            }
            // EACCES: another user's process, which a child of ours never is. ENOENT: gone meanwhile.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound) => Ownership::NotOurs,
            Err(_) => Ownership::Unknown,
        }
    }
    #[cfg(target_os = "macos")]
    {
        match std::process::Command::new("ps")
            .args(["-E", "-p", &pid.to_string(), "-o", "command="])
            .output()
        {
            Ok(out) if out.status.success() => {
                if String::from_utf8_lossy(&out.stdout).contains(&marker) { Ownership::Ours } else { Ownership::NotOurs }
            }
            _ => Ownership::Unknown,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (pid, marker);
        Ownership::Unknown
    }
}

pub fn is_alive(pid: u32) -> bool {
    crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists)
}

async fn wait_gone(pid: u32, wait: Duration) -> bool {
    let until = tokio::time::Instant::now() + wait;
    while is_alive(pid) {
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

/// Start the schedule's child, or `None` when one is already running or the schedule is blocked.
pub async fn start(s: &Server, id: i64, token: String, opts: impl FnOnce(String) -> SpawnOptions) -> Option<std::io::Result<ScriptProcess>> {
    if s.schedules.script(id).is_some() || s.schedules.is_blocked(id) {
        return None;
    }
    let child = match ScriptProcess::spawn(opts(token.clone())) {
        Ok(c) => c,
        Err(e) => return Some(Err(e)),
    };
    s.schedules.set_script(id, child.clone());
    let (pid, spawn_token) = (child.pid, token.clone());
    let _ = api::db(s.clone(), move |db| {
        db.execute(
            "INSERT INTO schedule_runtime(schedule_id,pid,token,started_at) VALUES(?,?,?,datetime('now')) ON CONFLICT(schedule_id) DO UPDATE SET pid=excluded.pid, token=excluded.token, started_at=excluded.started_at",
            rusqlite::params![id, pid, spawn_token],
        )?;
        Ok(())
    })
    .await;
    let (server, watched) = (s.clone(), child.clone());
    tokio::spawn(async move {
        watched.exited().await;
        server.schedules.clear_script(id, watched.pid);
        let _ = api::db(server, move |db| {
            // Only clears the row if it still names that child (a newer one may have started).
            db.execute("UPDATE schedule_runtime SET pid=NULL, token=NULL, last_exit_at=datetime('now') WHERE schedule_id=? AND token=?", rusqlite::params![id, token])?;
            Ok(())
        })
        .await;
    });
    Some(Ok(child))
}

/// Decide about one recorded child; true when the schedule is free to start.
async fn settle(id: i64, pid: u32, token: Option<&str>, kill_wait: Duration, unknown_wait: Duration) -> bool {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (id, kill_wait);
    if !is_alive(pid) {
        return true;
    }
    match token.map_or(Ownership::Unknown, |t| ownership(pid, t)) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Ownership::NotOurs => true,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Ownership::Ours => {
            plog!(Warn, "schedule-script", "", "Schedule {id}: killing child {pid}, left running by the previous server");
            if let Some(p) = crate::platform::ProcessId::from_u32(pid) {
                let _ = crate::platform::kill_pid(p);
            }
            wait_gone(pid, kill_wait).await
        }
        Ownership::Unknown => wait_gone(pid, unknown_wait).await,
    }
}

/// Run before any schedule starts. Children of a previous server are stopped or block their schedule.
pub async fn reconcile_leftovers(s: &Server) {
    let rows = api::db(s.clone(), |db| {
        let mut st = db.prepare("SELECT schedule_id,pid,token FROM schedule_runtime WHERE pid IS NOT NULL")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u32, r.get::<_, Option<String>>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .await
    .unwrap_or_default();
    let settled = futures_util::future::join_all(rows.into_iter().map(|(id, pid, token)| async move {
        (id, pid, settle(id, pid, token.as_deref(), Duration::from_secs(5), Duration::from_secs(10)).await)
    }))
    .await;
    for (id, pid, free) in settled {
        if free {
            let _ = api::db(s.clone(), move |db| {
                db.execute("UPDATE schedule_runtime SET pid=NULL, token=NULL WHERE schedule_id=?", [id])?;
                Ok(())
            })
            .await;
            s.schedules.unblock(id);
        } else {
            s.schedules.block(id, pid);
            plog!(Error, "schedule-script", "", "Schedule {id} will not start: its previous child {pid} is still running and could not be stopped");
        }
    }
}

/// Look again at a blocked schedule (on an explicit start); true when it may start now.
pub async fn retry_blocked(s: &Server, id: i64) -> bool {
    let Some(pid) = s.schedules.blocked_by(id) else { return true };
    if is_alive(pid) {
        return false;
    }
    s.schedules.unblock(id);
    let _ = api::db(s.clone(), move |db| {
        db.execute("UPDATE schedule_runtime SET pid=NULL, token=NULL WHERE schedule_id=?", [id])?;
        Ok(())
    })
    .await;
    true
}
