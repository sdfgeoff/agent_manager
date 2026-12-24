//! Shared board domain operations. The HTTP and MCP clients use this same contract.
use crate::{now, security, store::Store};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const STATUSES: [&str; 4] = ["discussion", "working", "done", "archived"];
pub const MAX_FILE: usize = 20 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Actor {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub kind: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Agent {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub worker: String,
    pub thread: String,
    pub persona: String,
    pub settings: Value,
    pub paused: bool,
    pub error: Option<String>,
}
pub fn migrate(db: &Connection) -> Result<()> {
    let existing: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='board_channels')",
        [],
        |r| r.get(0),
    )?;
    db.execute_batch("BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS board_actors(id TEXT PRIMARY KEY,handle TEXT NOT NULL UNIQUE,name TEXT NOT NULL,kind TEXT NOT NULL CHECK(kind IN ('human','agent')));
CREATE TABLE IF NOT EXISTS board_default_avatars(actor TEXT PRIMARY KEY REFERENCES board_actors(id) ON DELETE CASCADE,data BLOB NOT NULL,revision TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS board_avatars(actor TEXT PRIMARY KEY REFERENCES board_actors(id) ON DELETE CASCADE,data BLOB NOT NULL,revision TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS board_agents(id TEXT PRIMARY KEY REFERENCES board_actors(id),worker TEXT NOT NULL,thread TEXT NOT NULL,persona TEXT NOT NULL,settings TEXT NOT NULL,paused INTEGER NOT NULL DEFAULT 0,token_hash TEXT NOT NULL UNIQUE,error TEXT,UNIQUE(worker,thread));
CREATE TABLE IF NOT EXISTS board_channels(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL UNIQUE,description TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS board_agent_registrations(id TEXT PRIMARY KEY,worker TEXT NOT NULL REFERENCES workers(id) ON DELETE CASCADE,source_thread TEXT,token_hash TEXT,expires INTEGER NOT NULL,UNIQUE(worker,source_thread));
CREATE TABLE IF NOT EXISTS board_topics(id INTEGER PRIMARY KEY AUTOINCREMENT,channel INTEGER NOT NULL REFERENCES board_channels(id),title TEXT NOT NULL,body TEXT NOT NULL,status TEXT NOT NULL DEFAULT 'discussion' CHECK(status IN ('discussion','working','done','archived')),assignee TEXT REFERENCES board_actors(id),author TEXT NOT NULL REFERENCES board_actors(id),created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS board_replies(id INTEGER PRIMARY KEY AUTOINCREMENT,topic INTEGER NOT NULL REFERENCES board_topics(id),author TEXT NOT NULL REFERENCES board_actors(id),body TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS board_subscriptions(actor TEXT NOT NULL REFERENCES board_actors(id),kind TEXT NOT NULL CHECK(kind IN ('channel','topic')),target INTEGER NOT NULL,subscribed INTEGER NOT NULL,PRIMARY KEY(actor,kind,target));
CREATE TABLE IF NOT EXISTS board_events(id INTEGER PRIMARY KEY AUTOINCREMENT,topic INTEGER REFERENCES board_topics(id),actor TEXT NOT NULL REFERENCES board_actors(id),kind TEXT NOT NULL,payload TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS board_notifications(id INTEGER PRIMARY KEY AUTOINCREMENT,recipient TEXT NOT NULL REFERENCES board_actors(id),event INTEGER NOT NULL REFERENCES board_events(id),read_at INTEGER,delivered_at INTEGER,UNIQUE(recipient,event));
CREATE INDEX IF NOT EXISTS board_notification_delivery ON board_notifications(recipient,delivered_at,id);
CREATE INDEX IF NOT EXISTS board_topic_channel ON board_topics(channel,id);
CREATE INDEX IF NOT EXISTS board_reply_topic ON board_replies(topic,id);
CREATE TABLE IF NOT EXISTS board_attachments(id TEXT PRIMARY KEY,owner TEXT NOT NULL REFERENCES board_actors(id),name TEXT NOT NULL,mime TEXT NOT NULL,size INTEGER NOT NULL,topic INTEGER REFERENCES board_topics(id),reply INTEGER REFERENCES board_replies(id));
CREATE TABLE IF NOT EXISTS board_topic_events(id INTEGER PRIMARY KEY AUTOINCREMENT,topic INTEGER NOT NULL REFERENCES board_topics(id),actor TEXT NOT NULL REFERENCES board_actors(id),kind TEXT NOT NULL,old_value TEXT,new_value TEXT,after_reply INTEGER NOT NULL,created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS board_topic_events_page ON board_topic_events(topic,after_reply,id);
CREATE TRIGGER IF NOT EXISTS board_subscription_insert_event AFTER INSERT ON board_subscriptions WHEN NEW.kind='topic' AND NEW.subscribed=1 BEGIN
 INSERT INTO board_topic_events(topic,actor,kind,after_reply,created_at) VALUES(NEW.target,NEW.actor,'subscribed',COALESCE((SELECT MAX(id) FROM board_replies WHERE topic=NEW.target),0),unixepoch());
END;
CREATE TRIGGER IF NOT EXISTS board_subscription_update_event AFTER UPDATE OF subscribed ON board_subscriptions WHEN NEW.kind='topic' AND OLD.subscribed!=NEW.subscribed BEGIN
 INSERT INTO board_topic_events(topic,actor,kind,after_reply,created_at) VALUES(NEW.target,NEW.actor,CASE WHEN NEW.subscribed=1 THEN 'subscribed' ELSE 'unsubscribed' END,COALESCE((SELECT MAX(id) FROM board_replies WHERE topic=NEW.target),0),unixepoch());
END;
CREATE TABLE IF NOT EXISTS board_requests(actor TEXT NOT NULL,request TEXT NOT NULL,operation TEXT NOT NULL,input TEXT NOT NULL,result TEXT NOT NULL,PRIMARY KEY(actor,request));
")?;
    let has_archived = db
        .prepare("PRAGMA table_info(board_channels)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|c| c == "archived");
    if !has_archived {
        db.execute(
            "ALTER TABLE board_channels ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !existing {
        db.execute("INSERT INTO board_channels(name,description) VALUES('general','Shared conversations and work')", [])?;
    }
    db.execute_batch("COMMIT;")?;
    crate::avatars::ensure_defaults(db)?;
    Ok(())
}
fn actor_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Actor> {
    Ok(Actor {
        id: r.get(0)?,
        handle: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
    })
}
fn agent_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    let raw: String = r.get(6)?;
    Ok(Agent {
        id: r.get(0)?,
        handle: r.get(1)?,
        name: r.get(2)?,
        worker: r.get(3)?,
        thread: r.get(4)?,
        persona: r.get(5)?,
        settings: serde_json::from_str(&raw).unwrap_or(json!({})),
        paused: r.get(7)?,
        error: r.get(8)?,
    })
}
const AGENTS: &str = "SELECT a.id,a.handle,a.name,g.worker,g.thread,g.persona,g.settings,g.paused,g.error FROM board_agents g JOIN board_actors a ON a.id=g.id";
fn string<'a>(p: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    let v = p[key]
        .as_str()
        .with_context(|| format!("{key} is required"))?;
    ensure!(v.len() <= max, "{key} is too long");
    Ok(v)
}
fn number(p: &Value, key: &str) -> Result<i64> {
    p[key]
        .as_i64()
        .filter(|n| *n > 0)
        .with_context(|| format!("{key} must be a positive integer"))
}
fn handle(v: &str) -> Result<String> {
    let v = v.trim().to_lowercase();
    ensure!(
        (2..=40).contains(&v.len())
            && v.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c)),
        "Use 2–40 lowercase letters, digits, underscores or hyphens"
    );
    Ok(v)
}
fn topic(db: &Connection, id: i64) -> Result<Value> {
    let mut value = db.query_row("SELECT t.id,t.channel,t.title,t.body,t.status,t.assignee,t.author,t.created_at,t.updated_at,c.name FROM board_topics t JOIN board_channels c ON c.id=t.channel WHERE t.id=?1",[id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"channel":r.get::<_,i64>(1)?,"title":r.get::<_,String>(2)?,"body":r.get::<_,String>(3)?,"status":r.get::<_,String>(4)?,"assignee":r.get::<_,Option<String>>(5)?,"author":r.get::<_,String>(6)?,"createdAt":r.get::<_,i64>(7)?,"updatedAt":r.get::<_,i64>(8)?,"channelName":r.get::<_,String>(9)?}))).optional()?.context("Topic not found")?;
    value["latestPost"] = db
        .query_row(
            "SELECT author,created_at FROM board_replies WHERE topic=?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok(json!({"author":r.get::<_,String>(0)?,"createdAt":r.get::<_,i64>(1)?})),
        )
        .optional()?
        .unwrap_or_else(|| json!({"author":value["author"],"createdAt":value["createdAt"]}));
    value["threadAgent"] = crate::thread_agents::state(db, id)?.unwrap_or(Value::Null);
    Ok(value)
}
fn subscribe(tx: &Transaction<'_>, actor: &str, kind: &str, target: i64, yes: bool) -> Result<()> {
    tx.execute("INSERT INTO board_subscriptions VALUES(?1,?2,?3,?4) ON CONFLICT(actor,kind,target) DO UPDATE SET subscribed=excluded.subscribed",params![actor,kind,target,yes])?;
    Ok(())
}
fn attachments(db: &Connection, topic: i64, reply: Option<i64>) -> Result<Vec<Value>> {
    Ok(db.prepare("SELECT id,name,mime,size FROM board_attachments WHERE topic=?1 AND reply IS ?2 ORDER BY rowid")?.query_map(params![topic,reply],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"mime":r.get::<_,String>(2)?,"size":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?)
}
fn attach(
    tx: &Transaction<'_>,
    actor: &str,
    topic: i64,
    reply: Option<i64>,
    p: &Value,
) -> Result<()> {
    if let Some(ids) = p.get("attachments") {
        let ids = ids.as_array().context("attachments must be an array")?;
        ensure!(ids.len() <= 10, "At most 10 attachments per post");
        for id in ids {
            let id = id.as_str().context("Invalid attachment id")?;
            ensure!(tx.execute("UPDATE board_attachments SET topic=?1,reply=?2 WHERE id=?3 AND owner=?4 AND topic IS NULL",params![topic,reply,id,actor])?==1,"Attachment unavailable or already posted");
        }
    }
    Ok(())
}
fn publish(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    kind: &str,
    body: &str,
    reply: Option<i64>,
) -> Result<()> {
    let t = topic(tx, id)?;
    let channel = t["channel"].as_i64().unwrap();
    subscribe(tx, &actor.id, "topic", id, true)?;
    let mut recipients = BTreeSet::new();

    // Mentions deliberately resubscribe. Match complete ASCII handles, never substrings.
    for word in body.split(|c: char| !(c.is_ascii_alphanumeric() || "@_.-".contains(c))) {
        if let Some(mut name) = word.strip_prefix('@') {
            loop {
                let mentioned = tx
                    .query_row(
                        "SELECT id FROM board_actors a WHERE handle=?1 AND (kind='agent' OR EXISTS(SELECT 1 FROM users u WHERE a.id='human:'||u.username))",
                        [name.to_lowercase()],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                if let Some(id_actor) = mentioned {
                    subscribe(tx, &id_actor, "topic", id, true)?;
                    break;
                }
                // Try the complete handle first; only trailing sentence punctuation
                // may be removed. Never turn an unknown @bob.example into @bob.
                if let Some(shorter) = name.strip_suffix('.') {
                    name = shorter;
                } else {
                    break;
                }
            }
        }
    }
    for row in tx.prepare("SELECT actor FROM board_subscriptions WHERE subscribed=1 AND ((kind='topic' AND target=?1) OR (kind='channel' AND target=?2 AND ?3='created'))")?.query_map(params![id,channel,kind],|r|r.get::<_,String>(0))?{recipients.insert(row?);}
    recipients.remove(&actor.id);
    let payload = json!({"topic":id,"channel":channel,"channelName":t["channelName"],"title":t["title"],"kind":kind,"author":actor,"body":body,"status":t["status"],"assignee":t["assignee"],"reply":reply,"attachments":attachments(tx,id,reply)?});
    tx.execute(
        "INSERT INTO board_events(topic,actor,kind,payload,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![id, actor.id, kind, payload.to_string(), now()],
    )?;
    let event = tx.last_insert_rowid();
    for recipient in recipients {
        tx.execute(
            "INSERT INTO board_notifications(recipient,event) VALUES(?1,?2)",
            params![recipient, event],
        )?;
    }
    Ok(())
}

impl Store {
    pub fn board_human(&self, username: &str) -> Result<Actor> {
        let db = self.0.lock().unwrap();
        db.execute("INSERT OR IGNORE INTO board_actors SELECT 'human:'||username,username,username,'human' FROM users",[])?;
        crate::avatars::ensure_defaults(&db)?;
        Ok(db.query_row(
            "SELECT id,handle,name,kind FROM board_actors WHERE id=?1",
            [format!("human:{username}")],
            actor_row,
        )?)
    }
    pub fn board_agent_auth(&self, token: &str) -> Result<Option<Actor>> {
        Ok(self.0.lock().unwrap().query_row("SELECT a.id,a.handle,a.name,a.kind FROM board_actors a JOIN board_agents g ON a.id=g.id WHERE g.token_hash=?1",[security::digest(token)],actor_row).optional()?)
    }
    /// Reserve the identity before the worker starts MCP. Failed conversions
    /// retain their identity so a new UI request can resume the same binding.
    pub fn board_begin_registration(
        &self,
        requested: &str,
        worker: &str,
        thread: Option<&str>,
        token: &str,
    ) -> Result<String> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        if let Some((old_worker, old_thread)) = tx
            .query_row(
                "SELECT worker,source_thread FROM board_agent_registrations WHERE id=?1",
                [requested],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
        {
            ensure!(
                old_worker == worker && old_thread.as_deref() == thread,
                "Registration request id reused for another session"
            );
        }
        let saved = if let Some(thread) = thread {
            tx.query_row(
                "SELECT id FROM board_agent_registrations WHERE worker=?1 AND source_thread=?2",
                params![worker, thread],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        } else {
            None
        };
        let id = saved.unwrap_or_else(|| requested.to_owned());
        tx.execute("INSERT INTO board_agent_registrations(id,worker,source_thread,token_hash,expires) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET token_hash=excluded.token_hash,expires=excluded.expires",params![id,worker,thread,security::digest(token),now()+600])?;
        tx.commit()?;
        Ok(id)
    }
    pub fn board_end_registration(&self, id: &str, token_hash: &str) -> Result<()> {
        self.0.lock().unwrap().execute("UPDATE board_agent_registrations SET token_hash=NULL,expires=0 WHERE id=?1 AND token_hash=?2",params![id,token_hash])?;
        Ok(())
    }
    /// Bootstrap credentials grant catalogue discovery only, never board access.
    pub fn board_registration_discovery(&self, token: &str) -> Result<bool> {
        Ok(self.0.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM board_agent_registrations WHERE token_hash=?1 AND expires>?2)",params![security::digest(token),now()],|r|r.get(0))?)
    }
    pub fn board_agents(&self) -> Result<Vec<Agent>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .prepare(AGENTS)?
            .query_map([], agent_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn board_agent(&self, id: &str) -> Result<Agent> {
        self.board_agents()?
            .into_iter()
            .find(|a| a.id == id)
            .context("Agent not found")
    }
    pub fn board_add_agent(&self, a: &Agent, token: &str) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let h = handle(&a.handle)?;
        ensure!(
            !a.name.trim().is_empty() && a.name.len() <= 100,
            "Invalid name"
        );
        tx.execute(
            "INSERT INTO board_actors VALUES(?1,?2,?3,'agent')",
            params![a.id, h, a.name],
        )?;
        tx.execute("INSERT INTO board_agents(id,worker,thread,persona,settings,paused,token_hash) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![a.id,a.worker,a.thread,a.persona,a.settings.to_string(),a.paused,security::digest(token)])?;
        tx.execute("DELETE FROM board_agent_registrations WHERE id=?1", [&a.id])?;
        crate::avatars::ensure_defaults(&tx)?;
        tx.commit()?;
        Ok(())
    }
    pub fn board_edit_agent(
        &self,
        id: &str,
        name: &str,
        persona: &str,
        paused: bool,
    ) -> Result<()> {
        ensure!(
            !name.trim().is_empty() && name.len() <= 100 && persona.len() <= 100000,
            "Invalid agent settings"
        );
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        ensure!(
            tx.execute(
                "UPDATE board_actors SET name=?1 WHERE id=?2 AND kind='agent'",
                params![name, id]
            )? == 1,
            "Agent not found"
        );
        tx.execute(
            "UPDATE board_agents SET persona=?1,paused=?2,error=NULL WHERE id=?3",
            params![persona, paused, id],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn board_agent_settings(&self, id: &str, settings: &Value) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE board_agents SET settings=?1 WHERE id=?2",
            params![settings.to_string(), id],
        )?;
        Ok(())
    }
    pub fn board_agent_error(&self, id: &str, error: Option<&str>) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE board_agents SET error=?1 WHERE id=?2",
            params![error, id],
        )?;
        Ok(())
    }
    pub fn board_ack(&self, actor: &str, ids: &[i64]) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        for id in ids {
            tx.execute(
                "UPDATE board_notifications SET delivered_at=?1 WHERE id=?2 AND recipient=?3",
                params![now(), id, actor],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn board_pending(&self, actor: &str) -> Result<Vec<Value>> {
        notifications(&self.0.lock().unwrap(), actor, true, 0)
    }
    pub fn board_attachment(&self, actor: &Actor, id: &str) -> Result<(String, String, Vec<u8>)> {
        let db = self.0.lock().unwrap();
        let (owner, name, mime, published): (String, String, String, bool) = db
            .query_row(
                "SELECT owner,name,mime,topic IS NOT NULL FROM board_attachments WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .context("Attachment not found")?;
        ensure!(
            published || owner == actor.id,
            "Attachment is private until posted"
        );
        Ok((
            name,
            mime,
            std::fs::read(self.1.join("attachments").join(id))?,
        ))
    }
    pub fn board_avatar(&self, id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row("SELECT data FROM board_avatars WHERE actor=?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub fn board_avatar_image(&self, id: &str) -> Result<Option<(String, Vec<u8>)>> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT mime,data FROM (SELECT 0 priority,'image/png' mime,data FROM board_avatars WHERE actor=?1 UNION ALL SELECT 1,'image/svg+xml',data FROM board_default_avatars WHERE actor=?1) ORDER BY priority LIMIT 1",
            [id], |r|Ok((r.get(0)?,r.get(1)?)),
        ).optional()?)
    }
    pub fn board(&self, actor: &Actor, op: &str, p: &Value) -> Result<Value> {
        ensure!(p.is_object(), "Request must be an object");
        if op == "upload_attachment" {
            let data = STANDARD.decode(string(p, "data", MAX_FILE * 4 / 3 + 8)?)?;
            ensure!(data.len() <= MAX_FILE, "File exceeds 20 MB");
            let name = string(p, "name", 255)?
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("file");
            ensure!(
                !name.is_empty() && !name.chars().any(char::is_control),
                "Invalid file name"
            );
            let mime = string(p, "mime", 120)?;
            ensure!(
                mime.bytes().all(|c| c.is_ascii_graphic() || c == b' '),
                "Invalid content type"
            );
            let id = uuid::Uuid::new_v4().to_string();
            let dir = self.1.join("attachments");
            security::private_dir(&dir)?;
            security::private_write(&dir.join(&id), &data)?;
            if let Err(e) = self.0.lock().unwrap().execute(
                "INSERT INTO board_attachments(id,owner,name,mime,size) VALUES(?1,?2,?3,?4,?5)",
                params![id, actor.id, name, mime, data.len()],
            ) {
                let _ = std::fs::remove_file(dir.join(&id));
                return Err(e.into());
            }
            return Ok(json!({"id":id,"name":name,"mime":mime,"size":data.len()}));
        }
        if op == "read_attachment" {
            let id = string(p, "id", 100)?;
            let (name, mime, bytes) = self.board_attachment(actor, id)?;
            return Ok(
                json!({"id":id,"name":name,"mime":mime,"size":bytes.len(),"data":STANDARD.encode(bytes)}),
            );
        }
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let request = p["requestId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 100);
        if let Some(request)=request && let Some((old_op,input,result))=tx.query_row("SELECT operation,input,result FROM board_requests WHERE actor=?1 AND request=?2",params![actor.id,request],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?{ensure!(old_op==op&&serde_json::from_str::<Value>(&input)?==*p,"Request id reused with different input");return Ok(serde_json::from_str(&result)?);}
        let result = match op {
            "set_avatar" => {
                let target = p["actor"].as_str().unwrap_or(&actor.id);
                ensure!(
                    actor.kind == "human" || target == actor.id,
                    "You may only change your own avatar"
                );
                ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM board_actors a WHERE a.id=?1 AND (a.kind='agent' OR EXISTS(SELECT 1 FROM users u WHERE a.id='human:'||u.username)))", [target], |r| r.get::<_,bool>(0))?, "Active participant not found");
                if p["data"].is_null() {
                    tx.execute("DELETE FROM board_avatars WHERE actor=?1", [target])?;
                } else {
                    let bytes = STANDARD.decode(string(p, "data", 256 * 1024 * 4 / 3 + 8)?)?;
                    ensure!(bytes.len() <= 256 * 1024, "Avatar exceeds 256 KiB");
                    ensure!(
                        bytes.len() >= 33
                            && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                            && &bytes[12..16] == b"IHDR",
                        "Avatar must be a PNG image"
                    );
                    let width = u32::from_be_bytes(bytes[16..20].try_into()?);
                    let height = u32::from_be_bytes(bytes[20..24].try_into()?);
                    ensure!(
                        (1..=512).contains(&width) && (1..=512).contains(&height),
                        "Avatar dimensions must be at most 512×512 pixels"
                    );
                    let revision = security::digest(&STANDARD.encode(&bytes));
                    tx.execute("INSERT INTO board_avatars(actor,data,revision) VALUES(?1,?2,?3) ON CONFLICT(actor) DO UPDATE SET data=excluded.data,revision=excluded.revision", params![target,bytes,revision])?;
                }
                json!({"ok":true})
            }
            "create_reminder" | "update_reminder" | "cancel_reminder" | "list_reminders"
            | "read_reminder" => crate::reminders::operation(&tx, actor, op, p)?,
            "search" => crate::search::board_search(&tx, actor, p)?,
            "agent_activity" => {
                ensure!(actor.kind == "human", "Human account required");
                let agents=tx.prepare("SELECT a.id,a.worker,a.thread,a.paused,a.error,(SELECT COUNT(*) FROM board_notifications n WHERE n.recipient=a.id AND n.delivered_at IS NULL) FROM board_agents a")?.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"worker":r.get::<_,String>(1)?,"thread":r.get::<_,String>(2)?,"paused":r.get::<_,bool>(3)?,"error":r.get::<_,Option<String>>(4)?,"queued":r.get::<_,i64>(5)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                let topics=tx.prepare("SELECT id,title,channel,status,assignee FROM board_topics WHERE assignee IS NOT NULL AND status IN ('discussion','working') ORDER BY updated_at DESC,id DESC")?.query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"title":r.get::<_,String>(1)?,"channel":r.get::<_,i64>(2)?,"status":r.get::<_,String>(3)?,"assignee":r.get::<_,String>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                json!({"agents":agents,"topics":topics})
            }
            "agent_subscriptions" => {
                ensure!(actor.kind == "human", "Human account required");
                let id = string(p, "id", 100)?;
                let data=tx.prepare("SELECT target,subscribed FROM board_subscriptions WHERE actor=?1 AND kind='channel'")?.query_map([id],|r|Ok(json!({"target":r.get::<_,i64>(0)?,"subscribed":r.get::<_,bool>(1)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                json!({"data":data})
            }
            "overview" => {
                let people = tx
                    .prepare("SELECT a.id,a.handle,a.name,a.kind,(a.kind='agent' OR EXISTS(SELECT 1 FROM users u WHERE a.id='human:'||u.username)),COALESCE(v.revision,d.revision),v.actor IS NOT NULL FROM board_actors a LEFT JOIN board_avatars v ON v.actor=a.id LEFT JOIN board_default_avatars d ON d.actor=a.id ORDER BY kind,name")?
                    .query_map([], |r| {
                        let person = actor_row(r)?;
                        let image = r.get::<_,Option<String>>(5)?.map(|revision|format!("/api/avatars/{}?v={revision}",person.id));
                        let mut value = json!(person);
                        value["active"] = json!(r.get::<_,bool>(4)?);
                        value["avatarUrl"] = json!(image);
                        value["customAvatar"] = json!(r.get::<_,bool>(6)?);
                        Ok(value)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let channels=tx.prepare("SELECT c.id,c.name,c.description,COALESCE(s.subscribed,0),c.archived FROM board_channels c LEFT JOIN board_subscriptions s ON s.kind='channel' AND s.target=c.id AND s.actor=?1 ORDER BY c.name")?.query_map([&actor.id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"description":r.get::<_,String>(2)?,"subscribed":r.get::<_,bool>(3)?,"archived":r.get::<_,bool>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                json!({"me":actor,"people":people,"channels":channels,"statuses":STATUSES,"serverTime":now()})
            }
            "create_channel" => {
                let name = handle(string(p, "name", 40)?)?;
                let description = p["description"].as_str().unwrap_or("");
                ensure!(description.len() <= 4000, "Description too long");
                tx.execute(
                    "INSERT INTO board_channels(name,description) VALUES(?1,?2)",
                    params![name, description],
                )?;
                json!({"id":tx.last_insert_rowid(),"name":name,"description":description,"archived":false})
            }
            "archive_channel" => {
                let id = number(p, "channel")?;
                let archived = p["archived"].as_bool().context("archived is required")?;
                ensure!(
                    tx.execute(
                        "UPDATE board_channels SET archived=?2 WHERE id=?1",
                        params![id, archived]
                    )? == 1,
                    "Channel not found"
                );
                json!({"ok":true})
            }
            "delete_channel" => {
                let id = number(p, "channel")?;
                ensure!(
                    !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM board_topics WHERE channel=?1)",
                        [id],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "Only empty channels can be deleted; archive this channel to preserve its topics"
                );
                ensure!(
                    tx.execute("DELETE FROM board_channels WHERE id=?1", [id])? == 1,
                    "Channel not found"
                );
                tx.execute(
                    "DELETE FROM board_subscriptions WHERE kind='channel' AND target=?1",
                    [id],
                )?;
                json!({"ok":true})
            }
            "list_topics" => {
                let channel = p["channel"].as_i64();
                let before = p["before"].as_i64().unwrap_or(i64::MAX);
                let status = p["status"].as_str();
                let search = p["search"].as_str().unwrap_or("");
                ensure!(search.len() <= 200, "Search is too long");
                let sort = p["sort"].as_str().unwrap_or("created");
                ensure!(matches!(sort, "created" | "latest"), "Invalid topic sort");
                // Keep the topic-id cursor compatible with existing clients. For latest-post
                // ordering, resolve it to the same (post timestamp, topic id) ordering key.
                let ids=tx.prepare("WITH ranked AS (
                    SELECT t.*, CASE WHEN ?5='latest' THEN COALESCE(
                        (SELECT created_at FROM board_replies r WHERE r.topic=t.id ORDER BY id DESC LIMIT 1),
                        t.created_at) ELSE t.id END AS sort_key FROM board_topics t
                    )
                    SELECT id FROM ranked WHERE (?1 IS NULL OR channel=?1) AND (?1 IS NOT NULL OR channel IN (SELECT id FROM board_channels WHERE archived=0))
                    AND (sort_key,id)<(COALESCE((SELECT sort_key FROM ranked WHERE id=?2),9223372036854775807),?2)
                    AND (?3 IS NULL OR status=?3)
                    AND (?4='' OR instr(lower(title||' '||body),lower(?4))>0 OR EXISTS(SELECT 1 FROM board_replies r WHERE r.topic=ranked.id AND instr(lower(r.body),lower(?4))>0))
                    ORDER BY sort_key DESC,id DESC LIMIT 51")?.query_map(params![channel,before,status,search,sort],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;

                let mut data = Vec::new();
                for id in ids.iter().take(50) {
                    data.push(topic(&tx, *id)?);
                }
                json!({"data":data,"nextCursor":if ids.len()>50 {ids.get(49).copied()}else{None}})
            }
            "read_topic" => {
                let id = number(p, "topic")?;
                let mut t = topic(&tx, id)?;
                let before = if let Some(reply) = p["reply"].as_i64() {
                    ensure!(
                        tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM board_replies WHERE id=?1 AND topic=?2)",
                            params![reply, id],
                            |r| r.get::<_, bool>(0)
                        )?,
                        "Reply not found"
                    );
                    reply.saturating_add(1)
                } else {
                    p["before"].as_i64().unwrap_or(i64::MAX)
                };
                let mut rows = if let Some(requested) = p["page"].as_i64() {
                    ensure!(requested >= 0, "Page must be zero (latest) or positive");
                    let count: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM board_replies WHERE topic=?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    let pages = (count + 1 + 19) / 20;
                    let selected = if let Some(reply) = p["reply"].as_i64() {
                        let prior: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM board_replies WHERE topic=?1 AND id<?2",
                            params![id, reply],
                            |r| r.get(0),
                        )?;
                        (prior + 1) / 20 + 1
                    } else if requested == 0 {
                        pages
                    } else {
                        requested.min(pages)
                    };
                    t["page"] = json!(selected);
                    t["pageCount"] = json!(pages);
                    t["replyCount"] = json!(count);
                    t["postCount"] = json!(count + 1);
                    t["pageSize"] = json!(20);
                    t["nextCursor"] = Value::Null;
                    tx.prepare("SELECT id,author,body,created_at FROM board_replies WHERE topic=?1 ORDER BY id ASC LIMIT ?2 OFFSET ?3")?
                        .query_map(params![id,if selected==1 {19}else{20},((selected-1)*20-1).max(0)],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"author":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?,"createdAt":r.get::<_,i64>(3)?})))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    let rows=tx.prepare("SELECT id,author,body,created_at FROM board_replies WHERE topic=?1 AND id<?2 ORDER BY id DESC LIMIT 101")?.query_map(params![id,before],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"author":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?,"createdAt":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    let more = rows.len() > 100;
                    let mut rows = rows.into_iter().take(100).collect::<Vec<_>>();
                    rows.reverse();
                    t["nextCursor"] = if more {
                        rows.first().map(|r| r["id"].clone()).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    rows
                };
                for r in &mut rows {
                    r["attachments"] = json!(attachments(&tx, id, r["id"].as_i64())?);
                }
                t["replies"] = json!(rows);
                t["attachments"] = json!(attachments(&tx, id, None)?);
                t["subscribed"]=json!(tx.query_row("SELECT subscribed FROM board_subscriptions WHERE actor=?1 AND kind='topic' AND target=?2",params![actor.id,id],|r|r.get::<_,bool>(0)).optional()?.unwrap_or(false));
                t
            }
            "create_topic" => {
                let channel = number(p, "channel")?;
                let archived: bool = tx
                    .query_row(
                        "SELECT archived FROM board_channels WHERE id=?1",
                        [channel],
                        |r| r.get(0),
                    )
                    .optional()?
                    .context("Channel not found")?;
                ensure!(
                    !archived,
                    "Restore this archived channel before creating topics"
                );
                let body = string(p, "body", 200000)?;
                ensure!(
                    !body.trim().is_empty()
                        || p["attachments"].as_array().is_some_and(|a| !a.is_empty()),
                    "Add text or an attachment"
                );
                let title = p["title"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        body.lines()
                            .next()
                            .unwrap_or("Attachment")
                            .chars()
                            .take(100)
                            .collect()
                    });
                ensure!(title.len() <= 500, "Title is too long");
                tx.execute("INSERT INTO board_topics(channel,title,body,author,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![channel,title,body,actor.id,now()])?;
                let id = tx.last_insert_rowid();
                crate::thread_agents::reserve(&tx, actor, id, p)?;
                attach(&tx, &actor.id, id, None, p)?;
                publish(&tx, actor, id, "created", body, None)?;
                topic(&tx, id)?
            }
            "post_reply" => {
                let id = number(p, "topic")?;
                topic(&tx, id)?;
                let body = string(p, "body", 200000)?;
                ensure!(
                    !body.trim().is_empty()
                        || p["attachments"].as_array().is_some_and(|a| !a.is_empty()),
                    "Add text or an attachment"
                );
                tx.execute(
                    "INSERT INTO board_replies(topic,author,body,created_at) VALUES(?1,?2,?3,?4)",
                    params![id, actor.id, body, now()],
                )?;
                let reply = tx.last_insert_rowid();
                attach(&tx, &actor.id, id, Some(reply), p)?;
                tx.execute(
                    "UPDATE board_topics SET updated_at=?1 WHERE id=?2",
                    params![now(), id],
                )?;
                publish(&tx, actor, id, "reply", body, Some(reply))?;
                json!({"id":reply,"topic":id})
            }
            "update_topic" => {
                let id = number(p, "topic")?;
                let old = topic(&tx, id)?;
                let title = p["title"]
                    .as_str()
                    .unwrap_or(old["title"].as_str().unwrap());
                ensure!(
                    !title.trim().is_empty() && title.len() <= 500,
                    "Invalid title"
                );
                let status = p["status"]
                    .as_str()
                    .unwrap_or(old["status"].as_str().unwrap());
                ensure!(STATUSES.contains(&status), "Invalid status");
                ensure!(
                    p.get("assignee")
                        .is_none_or(|v| v.is_null() || v.is_string()),
                    "Assignee must be an actor id or null"
                );
                let assignee = if p.get("assignee").is_some() {
                    p["assignee"].as_str()
                } else {
                    old["assignee"].as_str()
                };
                if assignee != old["assignee"].as_str()
                    && let Some(a) = assignee
                {
                    ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM board_actors a WHERE id=?1 AND (kind='agent' OR EXISTS(SELECT 1 FROM users u WHERE a.id='human:'||u.username)))",[a],|r|r.get::<_,bool>(0))?,"Assignee is not an active participant");
                    subscribe(&tx, a, "topic", id, true)?;
                }
                for (kind, previous, next) in [
                    ("title", old["title"].as_str(), Some(title)),
                    ("status", old["status"].as_str(), Some(status)),
                    ("assignee", old["assignee"].as_str(), assignee),
                ] {
                    if previous != next {
                        tx.execute("INSERT INTO board_topic_events(topic,actor,kind,old_value,new_value,after_reply,created_at) VALUES(?1,?2,?3,?4,?5,COALESCE((SELECT MAX(id) FROM board_replies WHERE topic=?1),0),?6)",params![id,actor.id,kind,previous,next,now()])?;
                    }
                }
                tx.execute("UPDATE board_topics SET title=?1,status=?2,assignee=?3,updated_at=?4 WHERE id=?5",params![title,status,assignee,now(),id])?;
                if title != old["title"].as_str().unwrap() {
                    tx.execute("UPDATE board_actors SET name=?1 WHERE id=(SELECT id FROM board_thread_agents WHERE topic=?2)", params![crate::thread_agents::display_name(title),id])?;
                }
                if status != old["status"].as_str().unwrap()
                    && (status == "archived" || old["status"] == "archived")
                {
                    tx.execute("UPDATE board_agents SET paused=?1 WHERE id=(SELECT id FROM board_thread_agents WHERE topic=?2)", params![status == "archived",id])?;
                }
                publish(&tx, actor, id, "updated", "", None)?;
                topic(&tx, id)?
            }
            "list_topic_events" => {
                let id = number(p, "topic")?;
                topic(&tx, id)?;
                let after = p["after"].as_i64().unwrap_or(0);
                ensure!(after >= 0, "Invalid event cursor");
                let mut lower = 0;
                let mut upper = i64::MAX;
                if let Some(page) = p["page"].as_i64() {
                    let count: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM board_replies WHERE topic=?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    let pages = (count + 20) / 20;
                    ensure!(page >= 0 && page <= pages, "Invalid event page");
                    let page = if page == 0 { pages } else { page };
                    let boundary = |offset: i64| -> rusqlite::Result<Option<i64>> {
                        tx.query_row("SELECT id FROM board_replies WHERE topic=?1 ORDER BY id LIMIT 1 OFFSET ?2",params![id,offset],|r|r.get(0)).optional()
                    };
                    if page > 1 {
                        lower = boundary((page - 1) * 20 - 1)?.context("Event page not found")?;
                    }
                    upper = boundary(page * 20 - 1)?.unwrap_or(i64::MAX);
                }
                let mut data = tx.prepare("SELECT id,actor,kind,old_value,new_value,after_reply,created_at FROM board_topic_events WHERE topic=?1 AND id>?2 AND after_reply>=?3 AND after_reply<?4 ORDER BY id LIMIT 101")?
                    .query_map(params![id,after,lower,upper], |r|Ok(json!({"id":r.get::<_,i64>(0)?,"actor":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"from":r.get::<_,Option<String>>(3)?,"to":r.get::<_,Option<String>>(4)?,"afterReply":r.get::<_,i64>(5)?,"createdAt":r.get::<_,i64>(6)?})))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let more = data.len() > 100;
                data.truncate(100);
                let cursor = if more {
                    data.last().map(|e| e["id"].clone()).unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                json!({"data":data,"nextCursor":cursor})
            }
            "list_subscribers" => {
                let kind = string(p, "kind", 20)?;
                let target = number(p, "target")?;
                ensure!(
                    ["topic", "channel"].contains(&kind),
                    "Invalid subscription kind"
                );
                if kind == "topic" {
                    topic(&tx, target)?;
                } else {
                    ensure!(
                        tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM board_channels WHERE id=?1)",
                            [target],
                            |r| r.get::<_, bool>(0)
                        )?,
                        "Channel not found"
                    );
                }
                let data = tx.prepare("SELECT a.id,a.handle,a.name,a.kind FROM board_subscriptions s JOIN board_actors a ON a.id=s.actor WHERE s.kind=?1 AND s.target=?2 AND s.subscribed=1 AND (a.kind='agent' OR EXISTS(SELECT 1 FROM users u WHERE a.id='human:'||u.username)) ORDER BY a.name COLLATE NOCASE,a.id")?
                    .query_map(params![kind,target], actor_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                json!({"data":data})
            }
            "set_subscription" => {
                let kind = string(p, "kind", 20)?;
                let target = number(p, "target")?;
                ensure!(
                    ["topic", "channel"].contains(&kind),
                    "Invalid subscription kind"
                );
                if kind == "topic" {
                    topic(&tx, target)?;
                } else {
                    ensure!(
                        tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM board_channels WHERE id=?1)",
                            [target],
                            |r| r.get::<_, bool>(0)
                        )?,
                        "Channel not found"
                    );
                }
                let yes = p["subscribed"]
                    .as_bool()
                    .context("subscribed is required")?;
                let recipient = p["actor"].as_str().unwrap_or(&actor.id);
                ensure!(
                    recipient == actor.id || actor.kind == "human",
                    "Only humans may manage another participant's subscriptions"
                );
                subscribe(&tx, recipient, kind, target, yes)?;
                json!({"subscribed":yes})
            }
            "read_notification" => {
                let id = number(p, "id")?;
                let (raw,created,read):(String,i64,Option<i64>)=tx.query_row("SELECT e.payload,e.created_at,n.read_at FROM board_notifications n JOIN board_events e ON e.id=n.event WHERE n.id=?1 AND n.recipient=?2",params![id,actor.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.context("Notification not found")?;
                json!({"id":id,"event":serde_json::from_str::<Value>(&raw)?,"createdAt":created,"read":read.is_some()})
            }
            "list_notifications" => {
                json!({"data":notifications(&tx,&actor.id,false,p["before"].as_i64().unwrap_or(0))?})
            }
            "mark_read" => {
                let id = number(p, "id")?;
                tx.execute(
                    "UPDATE board_notifications SET read_at=?1 WHERE id=?2 AND recipient=?3",
                    params![now(), id, actor.id],
                )?;
                json!({"ok":true})
            }
            _ => bail!("Unknown board operation"),
        };
        if let Some(request) = request {
            tx.execute(
                "INSERT INTO board_requests VALUES(?1,?2,?3,?4,?5)",
                params![actor.id, request, op, p.to_string(), result.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(result)
    }
}
fn notifications(db: &Connection, actor: &str, pending: bool, before: i64) -> Result<Vec<Value>> {
    let sql = if pending {
        "SELECT n.id,e.payload,e.created_at,n.read_at FROM board_notifications n JOIN board_events e ON e.id=n.event WHERE n.recipient=?1 AND n.delivered_at IS NULL ORDER BY n.id LIMIT 100"
    } else {
        "SELECT n.id,e.payload,e.created_at,n.read_at FROM board_notifications n JOIN board_events e ON e.id=n.event WHERE n.recipient=?1 AND (?2=0 OR n.id<?2) ORDER BY n.id DESC LIMIT 100"
    };
    let mut s = db.prepare(sql)?;
    let row = |r: &rusqlite::Row<'_>| {
        let raw: String = r.get(1)?;
        let mut event = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
        if let Some(body) = event["body"].as_str()
            && body.chars().count() > 2000
        {
            let preview = body.chars().take(2000).collect::<String>();
            event["body"] = json!(preview);
            event["bodyTruncated"] = json!(true);
        }
        Ok(
            json!({"id":r.get::<_,i64>(0)?,"event":event,"createdAt":r.get::<_,i64>(2)?,"read":r.get::<_,Option<i64>>(3)?.is_some()}),
        )
    };
    if pending {
        Ok(s.query_map([actor], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    } else {
        Ok(s.query_map(params![actor, before], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (tempfile::TempDir, Store, Actor, Actor) {
        let dir = crate::test_support::tempdir();
        let store = Store::open(dir.path()).unwrap();
        store
            .set_user_password("alice", "unused-test-hash")
            .unwrap();
        store.set_user_password("bob", "unused-test-hash").unwrap();
        let alice = store.board_human("alice").unwrap();
        let bob = store.board_human("bob").unwrap();
        (dir, store, alice, bob)
    }
    #[test]
    fn topic_event_migration_starts_without_inventing_old_history() {
        let (dir, s, a, _b) = setup();
        let id = s
            .board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":"Existing topic"}),
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        s.0.lock().unwrap().execute_batch("DROP TRIGGER board_subscription_insert_event; DROP TRIGGER board_subscription_update_event; DROP TABLE board_topic_events;").unwrap();
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(
            s.board(&a, "list_topic_events", &json!({"topic":id}))
                .unwrap()["data"],
            json!([])
        );
        s.board(
            &a,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":true}),
        )
        .unwrap();
        assert_eq!(
            s.board(&a, "list_topic_events", &json!({"topic":id}))
                .unwrap()["data"],
            json!([])
        );
        s.board(
            &a,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":false}),
        )
        .unwrap();
        assert_eq!(
            s.board(&a, "list_topic_events", &json!({"topic":id}))
                .unwrap()["data"][0]["kind"],
            "unsubscribed"
        );
    }
    #[test]
    fn topic_events_record_changes_once_without_notifying_subscribers() {
        let (_dir, s, a, b) = setup();
        let id = s
            .board(&a, "create_topic", &json!({"channel":1,"body":"Events"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let events = || {
            s.board(&a, "list_topic_events", &json!({"topic":id}))
                .unwrap()["data"]
                .as_array()
                .unwrap()
                .clone()
        };
        assert_eq!(events().len(), 1);
        assert_eq!(events()[0]["kind"], "subscribed");
        let request =
            json!({"kind":"topic","target":id,"subscribed":true,"requestId":"event-subscribe"});
        s.board(&b, "set_subscription", &request).unwrap();
        s.board(&b, "set_subscription", &request).unwrap();
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":true}),
        )
        .unwrap();
        assert_eq!(events().len(), 2);
        assert!(s.board_pending(&a.id).unwrap().is_empty());
        assert!(s.board_pending(&b.id).unwrap().is_empty());
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":false}),
        )
        .unwrap();
        assert_eq!(events().last().unwrap()["kind"], "unsubscribed");
        s.board(&a, "post_reply", &json!({"topic":id,"body":"Hello @bob"}))
            .unwrap();
        assert_eq!(events().last().unwrap()["kind"], "subscribed");
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        let before = events().len();
        s.board(
            &a,
            "update_topic",
            &json!({"topic":id,"status":"working","title":"Renamed","assignee":b.id}),
        )
        .unwrap();
        let changed = events();
        assert_eq!(changed.len(), before + 3);
        assert_eq!(changed[before]["kind"], "title");
        assert_eq!(changed[before + 1]["from"], "discussion");
        assert_eq!(changed[before + 1]["to"], "working");
        assert_eq!(changed[before + 2]["to"], b.id);
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 2);
        s.board(
            &a,
            "update_topic",
            &json!({"topic":id,"status":"working","title":"Renamed","assignee":b.id}),
        )
        .unwrap();
        assert_eq!(events().len(), changed.len());
        assert!(
            s.board(&a, "list_topic_events", &json!({"topic":i64::MAX}))
                .is_err()
        );
        assert!(
            s.board(&a, "list_topic_events", &json!({"topic":id,"after":-1}))
                .is_err()
        );
    }
    #[test]
    fn topic_event_pages_follow_post_boundaries_and_survive_reopen() {
        let (dir, s, a, b) = setup();
        let id = s
            .board(&a, "create_topic", &json!({"channel":1,"body":"Events"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        for n in 0..19 {
            s.board(
                &a,
                "post_reply",
                &json!({"topic":id,"body":format!("Reply {n}")}),
            )
            .unwrap();
        }
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":true}),
        )
        .unwrap();
        let first = s
            .board(&a, "list_topic_events", &json!({"topic":id,"page":1}))
            .unwrap();
        assert_eq!(first["data"].as_array().unwrap().len(), 2);
        let reply = s
            .board(&a, "post_reply", &json!({"topic":id,"body":"Page two"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":false}),
        )
        .unwrap();
        let second = s
            .board(&a, "list_topic_events", &json!({"topic":id,"page":2}))
            .unwrap();
        assert_eq!(second["data"].as_array().unwrap().len(), 1);
        assert_eq!(second["data"][0]["afterReply"], reply);
        assert_eq!(
            first,
            s.board(&a, "list_topic_events", &json!({"topic":id,"page":1}))
                .unwrap()
        );
        for n in 0..205 {
            s.board(
                &b,
                "set_subscription",
                &json!({"kind":"topic","target":id,"subscribed":n%2==0}),
            )
            .unwrap();
        }
        let mut ids = BTreeSet::new();
        let mut after = 0;
        loop {
            let chunk = s
                .board(
                    &a,
                    "list_topic_events",
                    &json!({"topic":id,"page":0,"after":after}),
                )
                .unwrap();
            assert!(chunk["data"].as_array().unwrap().len() <= 100);
            for event in chunk["data"].as_array().unwrap() {
                assert!(ids.insert(event["id"].as_i64().unwrap()));
            }
            if let Some(next) = chunk["nextCursor"].as_i64() {
                after = next;
            } else {
                break;
            }
        }
        assert_eq!(ids.len(), 206);
        let posts = s
            .board(&a, "read_topic", &json!({"topic":id,"page":2}))
            .unwrap();
        assert_eq!(posts["postCount"], 21);
        assert_eq!(posts["pageCount"], 2);
        assert!(
            s.board(&a, "list_topic_events", &json!({"topic":id,"page":3}))
                .is_err()
        );
        let before = s
            .board(&a, "list_topic_events", &json!({"topic":id}))
            .unwrap();
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(
            before,
            s.board(&a, "list_topic_events", &json!({"topic":id}))
                .unwrap()
        );
    }
    #[test]
    fn subscriber_lists_follow_target_membership_and_active_accounts() {
        let (_dir, s, a, b) = setup();
        let c = s
            .board(&a, "create_channel", &json!({"name":"subscribers"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let t = s
            .board(&a, "create_topic", &json!({"channel":c,"body":"Hello"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let list = |kind: &str, target: i64| {
            s.board(
                &b,
                "list_subscribers",
                &json!({"kind":kind,"target":target}),
            )
        };
        assert_eq!(list("channel", c).unwrap()["data"], json!([]));
        assert_eq!(list("topic", t).unwrap()["data"][0]["id"], a.id);
        for kind in ["channel", "topic"] {
            let target = if kind == "channel" { c } else { t };
            s.board(
                &b,
                "set_subscription",
                &json!({"kind":kind,"target":target,"subscribed":true}),
            )
            .unwrap();
            assert!(
                list(kind, target).unwrap()["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["id"] == b.id)
            );
            s.board(
                &b,
                "set_subscription",
                &json!({"kind":kind,"target":target,"subscribed":false}),
            )
            .unwrap();
            assert!(
                !list(kind, target).unwrap()["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["id"] == b.id)
            );
        }
        s.remove_user("alice").unwrap();
        assert!(
            !list("topic", t).unwrap()["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == a.id)
        );
        assert!(list("channel", i64::MAX).is_err());
        assert!(list("topic", i64::MAX).is_err());
        assert!(list("invalid", c).is_err());
    }
    #[test]
    fn channel_archive_restore_delete_and_reopen() {
        let (dir, s, a, b) = setup();
        // An existing v0.6.14 database gains the archived column without losing data.
        {
            let db = s.0.lock().unwrap();
            db.execute("ALTER TABLE board_channels DROP COLUMN archived", [])
                .unwrap();
            migrate(&db).unwrap();
        }
        let c = s
            .board(&a, "create_channel", &json!({"name":"retired"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"channel","target":c,"subscribed":true}),
        )
        .unwrap();
        let topic = s
            .board(&a, "create_topic", &json!({"channel":c,"body":"Preserved"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        assert!(
            s.board(&a, "delete_channel", &json!({"channel":c}))
                .is_err()
        );
        s.board(&a, "archive_channel", &json!({"channel":c,"archived":true}))
            .unwrap();
        let overview = s.board(&a, "overview", &json!({})).unwrap();
        assert_eq!(
            overview["channels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == c)
                .unwrap()["archived"],
            true
        );
        assert!(
            s.board(&a, "create_topic", &json!({"channel":c,"body":"Blocked"}))
                .is_err()
        );
        assert!(
            s.board(&a, "list_topics", &json!({})).unwrap()["data"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            s.board(&a, "list_topics", &json!({"channel":c})).unwrap()["data"][0]["id"],
            topic
        );
        assert_eq!(
            s.board(&a, "read_topic", &json!({"topic":topic})).unwrap()["body"],
            "Preserved"
        );
        s.board(
            &b,
            "post_reply",
            &json!({"topic":topic,"body":"Still accessible"}),
        )
        .unwrap();
        s.board(
            &a,
            "archive_channel",
            &json!({"channel":c,"archived":false}),
        )
        .unwrap();
        s.board(&a, "create_topic", &json!({"channel":c,"body":"Restored"}))
            .unwrap();
        // Empty channels may be deleted, including general, and are not re-seeded at restart.
        s.board(&a, "delete_channel", &json!({"channel":1}))
            .unwrap();
        let empty = s
            .board(&a, "create_channel", &json!({"name":"empty"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"channel","target":empty,"subscribed":true}),
        )
        .unwrap();
        let request = json!({"channel":empty,"requestId":"delete-empty"});
        s.board(&a, "delete_channel", &request).unwrap();
        assert!(s.board(&a, "delete_channel", &request).is_ok());
        assert!(
            s.board(
                &a,
                "archive_channel",
                &json!({"channel":empty,"archived":false})
            )
            .is_err()
        );
        {
            let db = s.0.lock().unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT COUNT(*) FROM board_subscriptions WHERE kind='channel' AND target=?1",
                    [empty],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
        }
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        let channels = s.board(&a, "overview", &json!({})).unwrap()["channels"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0]["id"], c);
    }
    #[test]
    fn subscriptions_mentions_assignments_and_read_state_are_independent() {
        let (_dir, s, a, b) = setup();
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"channel","target":1,"subscribed":true}),
        )
        .unwrap();
        let t = s
            .board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":"Discuss a plan"}),
            )
            .unwrap();
        let id = t["id"].as_i64().unwrap();
        assert_eq!(t["status"], "discussion");
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        assert!(s.board_pending(&a.id).unwrap().is_empty());
        s.board(
            &a,
            "post_reply",
            &json!({"topic":id,"body":"Only channel subscribers do not get replies"}),
        )
        .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        s.board(&a, "post_reply", &json!({"topic":id,"body":"Hello @bob"}))
            .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 2);
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":false}),
        )
        .unwrap();
        s.board(
            &a,
            "post_reply",
            &json!({"topic":id,"body":"Hello @bobby is not a mention of bob"}),
        )
        .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 2);
        s.board(&a, "post_reply", &json!({"topic":id,"body":"Again @bob"}))
            .unwrap();
        s.board(
            &a,
            "post_reply",
            &json!({"topic":id,"body":"Subscribed again"}),
        )
        .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 4);
        let note = s.board_pending(&b.id).unwrap()[0]["id"].as_i64().unwrap();
        s.board(&b, "mark_read", &json!({"id":note})).unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 4);
        s.board_ack(&b.id, &[note]).unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 3);
        let inbox = s.board(&b, "list_notifications", &json!({})).unwrap();
        assert_eq!(inbox["data"].as_array().unwrap().len(), 4);
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":id,"subscribed":false}),
        )
        .unwrap();
        s.board(
            &a,
            "update_topic",
            &json!({"topic":id,"assignee":b.id,"status":"working"}),
        )
        .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 4);
        let t = s.board(&b, "read_topic", &json!({"topic":id})).unwrap();
        assert_eq!(t["subscribed"], true);
        assert_eq!(t["assignee"], b.id);
    }
    #[test]
    fn mutation_rollback_idempotency_and_attachment_privacy_survive_reopen() {
        let (dir, s, a, b) = setup();
        let f=s.board(&a,"upload_attachment",&json!({"name":"notes.txt","mime":"text/plain","data":STANDARD.encode(b"private draft")})).unwrap();
        let fid = f["id"].as_str().unwrap();
        assert!(s.board_attachment(&b, fid).is_err());
        assert_eq!(s.board_attachment(&a, fid).unwrap().2, b"private draft");
        let bad = json!({"channel":1,"body":"@bob","attachments":[fid,"missing"]});
        assert!(s.board(&a, "create_topic", &bad).is_err());
        assert!(s.board_pending(&b.id).unwrap().is_empty());
        assert!(
            s.board(&a, "list_topics", &json!({})).unwrap()["data"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(s.board_attachment(&b, fid).is_err());
        let p = json!({"channel":1,"body":"@bob review this","attachments":[fid],"requestId":"stable-create"});
        let first = s.board(&a, "create_topic", &p).unwrap();
        assert_eq!(s.board(&a, "create_topic", &p).unwrap(), first);
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        assert_eq!(s.board_attachment(&b, fid).unwrap().2, b"private draft");
        assert!(
            s.board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":"different","requestId":"stable-create"})
            )
            .is_err()
        );
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        assert_eq!(s.board(&a, "create_topic", &p).unwrap(), first);
        let page = s
            .board(&b, "read_topic", &json!({"topic":first["id"]}))
            .unwrap();
        assert_eq!(page["attachments"][0]["id"], fid);
    }
    #[test]
    fn agents_share_board_capabilities_but_cannot_manage_another_identity() {
        let (_dir, s, a, b) = setup();
        let key = s.enrollment().unwrap();
        let (worker, _) = s.enroll(&key, "worker").unwrap();
        let token = security::token();
        let id = uuid::Uuid::new_v4().to_string();
        s.board_add_agent(
            &Agent {
                id: id.clone(),
                handle: "sage".into(),
                name: "Sage".into(),
                worker,
                thread: "thread".into(),
                persona: "Be thoughtful".into(),
                settings: json!({}),
                paused: false,
                error: None,
            },
            &token,
        )
        .unwrap();
        let agent = s.board_agent_auth(&token).unwrap().unwrap();
        assert_eq!(agent.kind, "agent");
        s.board(
            &agent,
            "set_subscription",
            &json!({"kind":"channel","target":1,"subscribed":true}),
        )
        .unwrap();
        let subscribers = s
            .board(
                &agent,
                "list_subscribers",
                &json!({"kind":"channel","target":1}),
            )
            .unwrap();
        assert!(
            subscribers["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == agent.id)
        );
        assert!(!subscribers.to_string().contains(&token));

        let channel = s
            .board(&agent, "create_channel", &json!({"name":"agent-managed"}))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        s.board(
            &agent,
            "archive_channel",
            &json!({"channel":channel,"archived":true}),
        )
        .unwrap();
        s.board(
            &agent,
            "archive_channel",
            &json!({"channel":channel,"archived":false}),
        )
        .unwrap();
        s.board(&agent, "delete_channel", &json!({"channel":channel}))
            .unwrap();
        assert!(s.board_agent_auth("wrong").unwrap().is_none());
        let t = s
            .board(
                &agent,
                "create_topic",
                &json!({"channel":1,"body":"Hi @alice"}),
            )
            .unwrap();
        assert_eq!(t["author"], id);
        s.board(
            &agent,
            "update_topic",
            &json!({"topic":t["id"],"status":"working","assignee":b.id}),
        )
        .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        assert!(
            s.board(
                &agent,
                "set_subscription",
                &json!({"actor":a.id,"kind":"channel","target":1,"subscribed":true})
            )
            .is_err()
        );
        s.board(
            &a,
            "set_subscription",
            &json!({"actor":agent.id,"kind":"channel","target":1,"subscribed":true}),
        )
        .unwrap();
        assert!(
            s.board(&agent, "agent_subscriptions", &json!({"id":id}))
                .is_err()
        );
        let public = s.board(&a, "overview", &json!({})).unwrap().to_string();
        assert!(!public.contains(&token));
        assert!(!public.contains("token_hash"));
    }
    #[test]
    fn revoking_a_worker_disables_its_agent_tokens_and_preserves_board_history() {
        let (_dir, s, h, _) = setup();
        let key = s.enrollment().unwrap();
        let (worker, credential) = s.enroll(&key, "worker").unwrap();
        let mut tokens = Vec::new();
        for name in ["sage", "spark"] {
            let token = security::token();
            let id = uuid::Uuid::new_v4().to_string();
            s.board_add_agent(
                &Agent {
                    id,
                    handle: name.into(),
                    name: name.into(),
                    worker: worker.clone(),
                    thread: name.into(),
                    persona: String::new(),
                    settings: json!({}),
                    paused: false,
                    error: None,
                },
                &token,
            )
            .unwrap();
            let a = s.board_agent_auth(&token).unwrap().unwrap();
            s.board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":"Keep this history"}),
            )
            .unwrap();
            tokens.push(token);
        }
        s.revoke(&worker).unwrap();
        assert!(s.worker_for_token(&credential).unwrap().is_none());
        for token in tokens {
            assert!(s.board_agent_auth(&token).unwrap().is_none());
        }
        assert!(s.board_agents().unwrap().iter().all(|a| a.paused));
        assert_eq!(
            s.board(&h, "list_topics", &json!({})).unwrap()["data"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    #[test]
    fn dotted_mentions_match_complete_handles_before_sentence_punctuation() {
        let (_dir, s, a, b) = setup();
        s.set_user_password("bob.example", "a-test-password")
            .unwrap();
        let dotted = s.board_human("bob.example").unwrap();
        let t = s
            .board(
                &a,
                "create_topic",
                &json!({
                    "channel": 1, "body": "@bob.example. and @bob."
                }),
            )
            .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
        assert_eq!(s.board_pending(&dotted.id).unwrap().len(), 1);
        s.board(
            &b,
            "set_subscription",
            &json!({"kind":"topic","target":t["id"],"subscribed":false}),
        )
        .unwrap();
        s.board(
            &a,
            "post_reply",
            &json!({
                "topic":t["id"], "body":"@bob.unknown and mail@bob.example"
            }),
        )
        .unwrap();
        assert_eq!(s.board_pending(&b.id).unwrap().len(), 1);
    }

    #[test]
    fn removing_a_human_retains_authorship_but_stops_mentions_and_new_assignment() {
        let (_dir, s, a, b) = setup();
        let t = s
            .board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":"Keep my authorship"}),
            )
            .unwrap();
        s.board(
            &b,
            "update_topic",
            &json!({"topic":t["id"],"assignee":a.id}),
        )
        .unwrap();
        let before = s.board_pending(&a.id).unwrap().len();
        s.remove_user("alice").unwrap();
        s.board(
            &b,
            "post_reply",
            &json!({"topic":t["id"],"body":"@alice is no longer an active account"}),
        )
        .unwrap();
        assert_eq!(s.board_pending(&a.id).unwrap().len(), before);
        let overview = s.board(&b, "overview", &json!({})).unwrap();
        assert_eq!(
            overview["people"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == a.id)
                .unwrap()["active"],
            false
        );
        assert_eq!(
            s.board(&b, "read_topic", &json!({"topic":t["id"]}))
                .unwrap()["author"],
            a.id
        );
        s.board(
            &b,
            "update_topic",
            &json!({"topic":t["id"],"assignee":null}),
        )
        .unwrap();
        assert!(
            s.board(
                &b,
                "update_topic",
                &json!({"topic":t["id"],"assignee":a.id})
            )
            .is_err()
        );
    }
    #[test]
    fn latest_post_sort_paginates_and_ignores_metadata_updates() {
        let (_dir, s, a, b) = setup();
        for i in 0..55 {
            s.board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":format!("Topic {i}")}),
            )
            .unwrap();
        }
        // Explicit timestamps exercise ties and ensure metadata updates cannot bump topics.
        s.0.lock()
            .unwrap()
            .execute("UPDATE board_topics SET created_at=100,updated_at=9999", [])
            .unwrap();
        s.board(
            &b,
            "post_reply",
            &json!({"topic":1,"body":"Newest conversation"}),
        )
        .unwrap();
        s.0.lock()
            .unwrap()
            .execute("UPDATE board_replies SET created_at=200 WHERE topic=1", [])
            .unwrap();
        s.board(&a, "update_topic", &json!({"topic":2,"status":"working"}))
            .unwrap();
        let first = s
            .board(&a, "list_topics", &json!({"sort":"latest"}))
            .unwrap();
        assert_eq!(first["data"][0]["id"], 1);
        assert_eq!(
            first["data"][0]["latestPost"],
            json!({"author":b.id,"createdAt":200})
        );
        assert_eq!(first["data"][1]["id"], 55);
        assert_eq!(
            first["data"][1]["latestPost"],
            json!({"author":a.id,"createdAt":100})
        );
        let second = s
            .board(
                &a,
                "list_topics",
                &json!({"sort":"latest","before":first["nextCursor"]}),
            )
            .unwrap();
        let ids: Vec<i64> = first["data"]
            .as_array()
            .unwrap()
            .iter()
            .chain(second["data"].as_array().unwrap())
            .map(|v| v["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 55);
        assert_eq!(
            ids.iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            55
        );
        assert_eq!(ids.last(), Some(&2));
        let created = s
            .board(&a, "list_topics", &json!({"sort":"created"}))
            .unwrap();
        assert_eq!(created["data"][0]["id"], 55);
        assert_eq!(
            s.board(&a, "list_topics", &json!({})).unwrap()["data"],
            created["data"]
        );
        assert!(
            s.board(&a, "list_topics", &json!({"sort":"invalid"}))
                .is_err()
        );
        let filtered = s
            .board(
                &a,
                "list_topics",
                &json!({"sort":"latest","search":"Newest conversation"}),
            )
            .unwrap();
        assert_eq!(filtered["data"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["data"][0]["id"], 1);
    }

    #[test]
    fn numbered_pages_are_stable_and_reply_links_resolve_their_page() {
        let (_dir, s, a, _) = setup();
        let t = s
            .board(&a, "create_topic", &json!({"channel":1,"body":"Opening"}))
            .unwrap();
        let id = t["id"].as_i64().unwrap();
        let empty = s
            .board(&a, "read_topic", &json!({"topic":id,"page":0}))
            .unwrap();
        assert_eq!(empty["page"], 1);
        assert_eq!(empty["pageCount"], 1);
        assert_eq!(empty["replyCount"], 0);
        assert_eq!(empty["postCount"], 1);
        let mut replies = Vec::new();
        for n in 0..41 {
            replies.push(
                s.board(
                    &a,
                    "post_reply",
                    &json!({"topic":id,"body":format!("Reply {n}")}),
                )
                .unwrap()["id"]
                    .as_i64()
                    .unwrap(),
            );
        }
        let first = s
            .board(&a, "read_topic", &json!({"topic":id,"page":1}))
            .unwrap();
        assert_eq!(first["replies"].as_array().unwrap().len(), 19);
        assert_eq!(first["replies"][0]["id"], replies[0]);
        assert_eq!(first["replies"][18]["id"], replies[18]);
        let second = s
            .board(&a, "read_topic", &json!({"topic":id,"page":2}))
            .unwrap();
        assert_eq!(second["replies"].as_array().unwrap().len(), 20);
        assert_eq!(second["replies"][0]["id"], replies[19]);
        let latest = s
            .board(&a, "read_topic", &json!({"topic":id,"page":0}))
            .unwrap();
        assert_eq!(latest["page"], 3);
        assert_eq!(latest["pageCount"], 3);
        assert_eq!(latest["replies"].as_array().unwrap().len(), 2);
        let linked = s
            .board(
                &a,
                "read_topic",
                &json!({"topic":id,"page":0,"reply":replies[20]}),
            )
            .unwrap();
        assert_eq!(linked["page"], 2);
        assert_eq!(
            s.board(
                &a,
                "read_topic",
                &json!({"topic":id,"page":0,"reply":replies[18]})
            )
            .unwrap()["page"],
            1
        );
        assert_eq!(
            s.board(
                &a,
                "read_topic",
                &json!({"topic":id,"page":0,"reply":replies[19]})
            )
            .unwrap()["page"],
            2
        );
        assert_eq!(
            s.board(
                &a,
                "read_topic",
                &json!({"topic":id,"page":0,"reply":replies[39]})
            )
            .unwrap()["page"],
            3
        );
        assert_eq!(linked["replies"][19]["id"], replies[38]);
        s.board(&a, "post_reply", &json!({"topic":id,"body":"New reply"}))
            .unwrap();
        assert_eq!(
            s.board(&a, "read_topic", &json!({"topic":id,"page":1}))
                .unwrap()["replies"],
            first["replies"]
        );
        assert_eq!(
            s.board(&a, "read_topic", &json!({"topic":id,"page":999}))
                .unwrap()["page"],
            3
        );
        assert!(
            s.board(&a, "read_topic", &json!({"topic":id,"page":-1}))
                .is_err()
        );
        let other = s
            .board(&a, "create_topic", &json!({"channel":1,"body":"Other"}))
            .unwrap();
        assert!(
            s.board(
                &a,
                "read_topic",
                &json!({"topic":other["id"],"page":0,"reply":replies[0]})
            )
            .is_err()
        );
        // Legacy cursor clients retain their existing behavior.
        assert_eq!(
            s.board(&a, "read_topic", &json!({"topic":id,"reply":replies[0]}))
                .unwrap()["replies"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn topic_and_reply_pagination_does_not_lose_hidden_or_older_work() {
        let (_dir, s, a, _) = setup();
        for i in 0..55 {
            s.board(
                &a,
                "create_topic",
                &json!({"channel":1,"body":format!("Topic {i}")}),
            )
            .unwrap();
        }
        let first = s.board(&a, "list_topics", &json!({"channel":1})).unwrap();
        assert_eq!(first["data"].as_array().unwrap().len(), 50);
        let second = s
            .board(
                &a,
                "list_topics",
                &json!({"channel":1,"before":first["nextCursor"]}),
            )
            .unwrap();
        assert_eq!(second["data"].as_array().unwrap().len(), 5);
        for i in 0..105 {
            s.board(
                &a,
                "post_reply",
                &json!({"topic":1,"body":format!("Reply {i}")}),
            )
            .unwrap();
        }
        let page = s.board(&a, "read_topic", &json!({"topic":1})).unwrap();
        assert_eq!(page["replies"].as_array().unwrap().len(), 100);
        let older = s
            .board(
                &a,
                "read_topic",
                &json!({"topic":1,"before":page["nextCursor"]}),
            )
            .unwrap();
        assert_eq!(older["replies"].as_array().unwrap().len(), 5);
        assert_eq!(
            s.board(&a, "list_topics", &json!({"search":"Reply 104"}))
                .unwrap()["data"][0]["id"],
            1
        );
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    #[test]
    fn bootstrap_is_discovery_only_scoped_and_promoted_atomically() {
        let dir = crate::test_support::tempdir();
        let s = Store::open(dir.path()).unwrap();
        let key = s.enrollment().unwrap();
        let (worker, _) = s.enroll(&key, "test").unwrap();
        let first = security::token();
        let id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            s.board_begin_registration(&id, &worker, Some("thread"), &first)
                .unwrap(),
            id
        );
        assert!(s.board_registration_discovery(&first).unwrap());
        assert!(s.board_agent_auth(&first).unwrap().is_none());
        s.board_end_registration(&id, &security::digest(&first))
            .unwrap();
        assert!(!s.board_registration_discovery(&first).unwrap());
        let second = security::token();
        assert_eq!(
            s.board_begin_registration(
                &uuid::Uuid::new_v4().to_string(),
                &worker,
                Some("thread"),
                &second
            )
            .unwrap(),
            id
        );
        // A late cleanup must not revoke a newer attempt's credential.
        s.board_end_registration(&id, &security::digest(&first))
            .unwrap();
        assert!(s.board_registration_discovery(&second).unwrap());
        let a = Agent {
            id: id.clone(),
            handle: "new-agent".into(),
            name: "New agent".into(),
            worker: worker.clone(),
            thread: "thread".into(),
            persona: "Keep this".into(),
            settings: json!({}),
            paused: false,
            error: None,
        };
        s.board_add_agent(&a, &second).unwrap();
        assert!(s.board_agent_auth(&second).unwrap().is_some());
        assert!(!s.board_registration_discovery(&second).unwrap());
        let third = security::token();
        let other = uuid::Uuid::new_v4().to_string();
        s.board_begin_registration(&other, &worker, Some("another"), &third)
            .unwrap();
        s.0.lock()
            .unwrap()
            .execute(
                "UPDATE board_agent_registrations SET expires=0 WHERE id=?1",
                [&other],
            )
            .unwrap();
        assert!(!s.board_registration_discovery(&third).unwrap());
        s.revoke(&worker).unwrap();
        assert_eq!(
            s.0.lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM board_agent_registrations", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }
}
