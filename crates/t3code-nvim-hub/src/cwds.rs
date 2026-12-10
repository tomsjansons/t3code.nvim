//! Where each listed thread works, read ahead so `term.open` (`t`) and `complete` don't wait.
//!
//! T3's list rows carry no `worktreePath` (only `t3_thread_read` has it), and a thread without
//! one works in its project's root, so the list alone can't say where a thread's shell starts.
//! The hub remembers the worktree per `(env, thread)`, with the `updatedAt` it is good for
//! (a worktree appears with a thread's first turn and moves on a handoff, and both update
//! the thread). It learns it from every read of a thread: the list's tail and pending-count
//! reads, `term.open`'s and `complete`'s own reads, and, after each listing, a background
//! read of every listed thread it doesn't know yet (newest first, a few at a time, on the
//! poll lane, after the list is out, so the list never waits for them).
use crate::calls::{Call, TIMEOUT};
use crate::io::{ErrorInfo, Lane};
use crate::Hub;
use chrono::TimeZone;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use t3code_nvim_model::{Get, Obj, ThreadKey};

/// Background worktree reads in flight per machine.
const CWD_READS: usize = 4;

/// `(env, thread)`.
type Key = (String, String);

#[derive(Debug, Default)]
pub(crate) struct Cwds {
    /// The thread's `worktreePath` (`None`: it works in its project root), and the
    /// `updatedAt` that is good for.
    known: HashMap<Key, (String, Option<String>)>,
    /// Background reads in flight.
    reading: HashSet<Key>,
    /// Background reads that failed, and the `updatedAt` they were for: not tried again
    /// until the thread changes.
    failed: HashMap<Key, String>,
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Remember the worktree a `t3_thread_read` answer (`d`) gives, as good for `at` (else the
    /// read thread's own `updatedAt`).
    pub(crate) fn remember_cwd(&mut self, env: &str, d: &Obj, at: Option<&str>) {
        let Some(t) = d.get("thread").and_then(Value::as_object) else { return };
        if !t.contains_key("worktreePath") {
            return;
        }
        let (Some(tid), Some(at)) = (t.s("threadId"), at.or(t.s("updatedAt"))) else { return };
        let wt = t.s("worktreePath").map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let k = (env.to_string(), tid.to_string());
        self.cwds.failed.remove(&k);
        self.cwds.known.insert(k, (at.to_string(), wt));
    }

    /// The thread's listed row, if it names the thread's worktree: when the list gave a
    /// `worktreePath`, or the hub knows one for the row's `updatedAt`. `None`: read the thread.
    ///
    /// Only a worktree is taken on trust. "No worktree" (a `null`, from the list or a
    /// background read) means the project root, and is always confirmed by a full read
    /// first: for threads on a linked machine it has been wrong while that read was right,
    /// which put every terminal there in the project root.
    pub(crate) fn listed_row_with_cwd(&self, key: &ThreadKey) -> Option<Obj> {
        let row = self.listed_row(key)?;
        if row.s("worktreePath").is_some_and(|s| !s.trim().is_empty()) {
            return Some(row.clone());
        }
        let (at, wt) = self.cwds.known.get(&(key.env().to_string(), key.thread().to_string()))?;
        let wt = wt.as_ref().filter(|_| at == row.st("updatedAt"))?;
        let mut row = row.clone();
        row.insert("worktreePath".into(), Value::from(wt.clone()));
        Some(row)
    }

    /// After a listing (or a background read): forget threads the machine no longer lists and
    /// read the worktrees it doesn't know.
    pub(crate) fn fill_cwds(&mut self, env: &str) {
        let Some(e) = self.envs.iter().find(|e| e.env.id == env) else { return };
        let listed: HashMap<&str, &str> = e.rows.iter().map(|r| (r.st("threadId"), r.st("updatedAt"))).collect();
        let c = &mut self.cwds;
        c.known.retain(|k, _| k.0 != env || listed.contains_key(k.1.as_str()));
        c.failed.retain(|k, at| k.0 != env || listed.get(k.1.as_str()) == Some(&at.as_str()));
        let busy = c.reading.iter().filter(|k| k.0 == env).count();
        let todo: Vec<(String, String)> = e
            .rows
            .iter()
            .filter(|r| !r.contains_key("worktreePath") && !r.st("threadId").is_empty())
            .filter(|r| {
                let k = (env.to_string(), r.st("threadId").to_string());
                let at = r.st("updatedAt");
                !c.reading.contains(&k)
                    && c.known.get(&k).is_none_or(|(a, _)| a != at)
                    && c.failed.get(&k).is_none_or(|a| a != at)
            })
            .take(CWD_READS.saturating_sub(busy))
            .map(|r| (r.st("threadId").to_string(), r.st("updatedAt").to_string()))
            .collect();
        let arg = crate::calls::list_env_arg(&e.env);
        for (tid, at) in todo {
            self.cwds.reading.insert((env.to_string(), tid.clone()));
            // only the thread header is wanted; one short item is the least a read returns
            let args =
                json!({"environmentId": arg, "threadId": tid, "view": "activity", "limit": 1, "maxCharsPerItem": 1});
            self.call_t3(
                env,
                "t3_thread_read",
                args,
                TIMEOUT,
                Lane::Poll,
                Call::Cwd { env: env.to_string(), thread: tid, at },
            );
        }
    }

    /// A background worktree read came back.
    pub(crate) fn cwd_result(&mut self, env: &str, thread: String, at: String, result: Result<Obj, ErrorInfo>) {
        let k = (env.to_string(), thread);
        self.cwds.reading.remove(&k);
        match result {
            // good for the listed `updatedAt` it was read for: the read is at least as new
            Ok(d) if d.get("thread").and_then(|t| t.get("worktreePath")).is_some() => {
                self.remember_cwd(env, &d, Some(&at))
            }
            _ => {
                self.cwds.failed.insert(k, at);
            }
        }
        self.fill_cwds(env);
    }
}
