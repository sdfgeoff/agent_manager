//! Durable provisioning of ordinary agents for newly created topics.
use crate::{board::Actor, store::Store};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Defaults {
    pub instructions: String,
    pub worker: Option<String>,
    pub model: Option<String>,
}
impl Default for Defaults {
    fn default() -> Self {
        Self { instructions: "You are a persistent AgentForum participant. Respond to board notifications by reading the referenced thread through MCP. Use explicit board tools to publish. Create new topics only for deliberate new work: each new topic creates another agent. Your home thread is your initial subscription; participate through normal board notifications.".into(), worker: None, model: None }
    }
}
pub fn display_name(title: &str) -> String {
    let mut name = String::new();
    for c in title.chars() {
        if name.len() + c.len_utf8() > 100 {
            break;
        }
        name.push(c);
    }
    name
}
pub fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS board_thread_agents(topic INTEGER PRIMARY KEY REFERENCES board_topics(id),id TEXT NOT NULL UNIQUE,worker TEXT,config TEXT NOT NULL,ready INTEGER NOT NULL DEFAULT 0,error TEXT);")?;
    Ok(())
}
fn defaults(db: &Connection) -> Result<Defaults> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key='thread-agent-defaults'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default())
}
pub fn reserve(tx: &Transaction<'_>, actor: &Actor, topic: i64, p: &Value) -> Result<()> {
    let defaults = defaults(tx)?;
    let parent: Option<(String, String)> = tx
        .query_row(
            "SELECT worker,settings FROM board_agents WHERE id=?1",
            [&actor.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let worker = p["worker"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| parent.as_ref().map(|a| a.0.clone()))
        .or(defaults.worker)
        .or(tx
            .query_row(
                "SELECT id FROM workers ORDER BY created_at,id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?);
    if let Some(worker) = &worker {
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM workers WHERE id=?1)",
                [worker],
                |r| r.get::<_, bool>(0)
            )?,
            "Worker not found"
        );
    }
    let inherited: Value = parent
        .map(|a| serde_json::from_str(&a.1))
        .transpose()?
        .unwrap_or(json!({}));
    let model = p["model"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| inherited["model"].as_str().map(str::to_owned))
        .or(defaults.model);
    ensure!(
        model
            .as_ref()
            .is_none_or(|s| !s.trim().is_empty() && s.len() <= 200),
        "Invalid model"
    );
    let mut settings = json!({"sandbox":"workspace-write","approvalPolicy":"on-request"});
    if let Some(model) = model {
        settings["model"] = json!(model);
    }
    // Match the existing Create agent UI defaults; do not inherit a parent's elevated settings.
    let config = json!({"persona":defaults.instructions,"settings":settings});
    tx.execute(
        "INSERT INTO board_thread_agents(topic,id,worker,config) VALUES(?1,?2,?3,?4)",
        params![
            topic,
            uuid::Uuid::new_v4().to_string(),
            worker,
            config.to_string()
        ],
    )?;
    Ok(())
}
pub fn state(db: &Connection, topic: i64) -> Result<Option<Value>> {
    Ok(db.query_row("SELECT id,worker,ready,error FROM board_thread_agents WHERE topic=?1", [topic], |r| Ok(json!({"id":r.get::<_,String>(0)?,"worker":r.get::<_,Option<String>>(1)?,"ready":r.get::<_,bool>(2)?,"error":r.get::<_,Option<String>>(3)?}))).optional()?)
}
#[derive(Debug)]
pub struct Pending {
    pub topic: i64,
    pub id: String,
    pub worker: Option<String>,
    pub name: String,
    pub config: Value,
}
impl Store {
    pub fn thread_agent_defaults(&self) -> Result<Defaults> {
        defaults(&self.0.lock().unwrap())
    }
    pub fn set_thread_agent_defaults(&self, value: &Defaults) -> Result<()> {
        ensure!(
            value.instructions.len() <= 100000,
            "Instructions are too long"
        );
        ensure!(
            value
                .model
                .as_ref()
                .is_none_or(|s| !s.trim().is_empty() && s.len() <= 200),
            "Invalid model"
        );
        let db = self.0.lock().unwrap();
        if let Some(worker) = &value.worker {
            ensure!(
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workers WHERE id=?1)",
                    [worker],
                    |r| r.get::<_, bool>(0)
                )?,
                "Worker not found"
            );
        }
        db.execute("INSERT INTO settings(key,value) VALUES('thread-agent-defaults',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [serde_json::to_string(value)?])?;
        Ok(())
    }
    pub fn pending_thread_agents(&self) -> Result<Vec<Pending>> {
        let db = self.0.lock().unwrap();
        let fallback = defaults(&db)?.worker.or(db
            .query_row(
                "SELECT id FROM workers ORDER BY created_at,id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?);
        db.execute(
            "UPDATE board_thread_agents SET worker=?1,error=NULL WHERE worker IS NULL AND ready=0",
            [fallback],
        )?;
        Ok(db.prepare("SELECT j.topic,j.id,j.worker,t.title,j.config FROM board_thread_agents j JOIN board_topics t ON t.id=j.topic WHERE ready=0 ORDER BY j.topic")?.query_map([], |r| {
            let raw: String = r.get(4)?;
            Ok(Pending {topic:r.get(0)?,id:r.get(1)?,worker:r.get(2)?,name:r.get(3)?,config:serde_json::from_str(&raw).unwrap_or(json!({}))})
        })?.collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn thread_agent_error(&self, topic: i64, error: Option<&str>) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE board_thread_agents SET error=?1 WHERE topic=?2",
            params![error, topic],
        )?;
        Ok(())
    }
    pub fn finish_thread_agent(&self, topic: i64, id: &str) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let ready: bool = tx
            .query_row(
                "SELECT ready FROM board_thread_agents WHERE topic=?1 AND id=?2",
                params![topic, id],
                |r| r.get(0),
            )
            .context("Thread agent reservation not found")?;
        if ready {
            return Ok(());
        }
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM board_agents WHERE id=?1)",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
            "Agent not registered"
        );
        tx.execute("INSERT INTO board_subscriptions(actor,kind,target,subscribed) VALUES(?1,'topic',?2,1) ON CONFLICT(actor,kind,target) DO UPDATE SET subscribed=1", params![id,topic])?;
        // Cover all activity while startup was pending, using the original events.
        tx.execute("INSERT OR IGNORE INTO board_notifications(recipient,event) SELECT ?1,id FROM board_events WHERE topic=?2 AND actor<>?1 ORDER BY id", params![id,topic])?;
        let title: String =
            tx.query_row("SELECT title FROM board_topics WHERE id=?1", [topic], |r| {
                r.get(0)
            })?;
        tx.execute(
            "UPDATE board_actors SET name=?1 WHERE id=?2",
            params![display_name(&title), id],
        )?;
        tx.execute(
            "UPDATE board_thread_agents SET ready=1,error=NULL WHERE topic=?1",
            [topic],
        )?;
        tx.execute("UPDATE board_agents SET paused=(SELECT status='archived' FROM board_topics WHERE id=?1) WHERE id=?2", params![topic,id])?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{board::Agent, security};
    fn setup() -> (tempfile::TempDir, Store, Actor, String) {
        let dir = crate::test_support::tempdir();
        let store = Store::open(dir.path()).unwrap();
        store
            .set_password(&security::hash_password("thread test password").unwrap())
            .unwrap();
        let actor = store.board_human("admin").unwrap();
        let key = store.enrollment().unwrap();
        let (worker, _) = store.enroll(&key, "thread-worker").unwrap();
        (dir, store, actor, worker)
    }
    #[test]
    fn reservations_survive_restart_and_retries_keep_original_events() {
        let (dir, store, human, worker) = setup();
        store
            .set_thread_agent_defaults(&Defaults {
                instructions: "original".into(),
                worker: Some(worker.clone()),
                model: Some("model-a".into()),
            })
            .unwrap();
        let input = json!({"channel":1,"body":"A new task","requestId":"one"});
        let topic = store.board(&human, "create_topic", &input).unwrap();
        assert_eq!(store.board(&human, "create_topic", &input).unwrap(), topic);
        let topic_id = topic["id"].as_i64().unwrap();
        store
            .board(
                &human,
                "post_reply",
                &json!({"topic":topic_id,"body":"During startup"}),
            )
            .unwrap();
        store
            .set_thread_agent_defaults(&Defaults {
                instructions: "changed".into(),
                worker: Some(worker.clone()),
                model: None,
            })
            .unwrap();
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        let jobs = store.pending_thread_agents().unwrap();
        assert_eq!(jobs.len(), 1);
        let job = &jobs[0];
        assert_eq!(job.config["persona"], "original");
        assert_eq!(job.config["settings"]["model"], "model-a");
        assert_eq!(job.worker.as_ref(), Some(&worker));
        assert!(store.finish_thread_agent(topic_id, &job.id).is_err());
        let a = Agent {
            id: job.id.clone(),
            handle: "new-thread-agent".into(),
            name: job.name.clone(),
            worker,
            thread: "persistent-session".into(),
            persona: "original".into(),
            settings: job.config["settings"].clone(),
            paused: true,
            error: None,
        };
        store.board_add_agent(&a, "private-test-token").unwrap();
        store.finish_thread_agent(topic_id, &a.id).unwrap();
        let notes = store.board_pending(&a.id).unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0]["event"]["kind"], "created");
        assert_eq!(notes[1]["event"]["kind"], "reply");
        store.finish_thread_agent(topic_id, &a.id).unwrap();
        assert_eq!(store.board_pending(&a.id).unwrap(), notes);
        store
            .board(
                &human,
                "post_reply",
                &json!({"topic":topic_id,"body":"After startup"}),
            )
            .unwrap();
        assert_eq!(store.board_pending(&a.id).unwrap().len(), 3);
        assert!(store.pending_thread_agents().unwrap().is_empty());
        assert!(!store.board_agent(&a.id).unwrap().paused);
        store
            .board(
                &human,
                "update_topic",
                &json!({"topic":topic_id,"title":"Renamed","status":"archived"}),
            )
            .unwrap();
        let changed = store.board_agent(&a.id).unwrap();
        assert_eq!(changed.name, "Renamed");
        assert!(changed.paused);
        store
            .board(
                &human,
                "update_topic",
                &json!({"topic":topic_id,"status":"done"}),
            )
            .unwrap();
        assert!(!store.board_agent(&a.id).unwrap().paused);
    }
    #[test]
    fn agent_topics_inherit_selection_but_use_forum_instructions() {
        let (_dir, store, human, worker) = setup();
        let parent = Agent {
            id: uuid::Uuid::new_v4().to_string(),
            handle: "parent-agent".into(),
            name: "Parent".into(),
            worker: worker.clone(),
            thread: "parent-session".into(),
            persona: "private parent persona".into(),
            settings: json!({"model":"parent-model","sandbox":"danger-full-access"}),
            paused: false,
            error: None,
        };
        store.board_add_agent(&parent, "parent-token").unwrap();
        let actor = store.board_agent_auth("parent-token").unwrap().unwrap();
        let t = store
            .board(
                &actor,
                "create_topic",
                &json!({"channel":1,"body":"Child task"}),
            )
            .unwrap();
        let job = store.pending_thread_agents().unwrap().remove(0);
        assert_eq!(job.topic, t["id"]);
        assert_eq!(job.worker, Some(worker));
        assert_eq!(
            job.config["settings"],
            json!({"model":"parent-model","sandbox":"workspace-write","approvalPolicy":"on-request"})
        );
        assert_ne!(job.config["persona"], parent.persona);
        let invalid = store.board(
            &human,
            "create_topic",
            &json!({"channel":1,"body":"Invalid","worker":"missing-worker"}),
        );
        assert!(invalid.is_err());
        assert_eq!(store.pending_thread_agents().unwrap().len(), 1);
    }
}
