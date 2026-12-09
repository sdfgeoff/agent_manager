import React, { useEffect, useState } from "react";
import { board, rpc } from "./api";
import { useApp } from "./context";
import { ErrorMessage, BusyButton } from "./components";

export function ThreadAgentOptions({ value, onChange }) {
  const app = useApp();
  const workers = app.workers.filter(
    (w) => !w.online || w.capabilities?.includes("board-agents"),
  );
  const [models, setModels] = useState([]);
  const [defaults, setDefaults] = useState(null);
  useEffect(() => {
    board("thread_agent_defaults", {}).then(setDefaults).catch(setError);
  }, []);
  const [error, setError] = useState(null);
  const selected = workers.find((w) => w.id === value.worker);
  useEffect(() => {
    if (!value.worker && workers.length && defaults)
      onChange({
        worker:
          workers.find((w) => w.id === defaults.worker)?.id ||
          workers.find((w) => w.online)?.id ||
          workers[0].id,
        model: defaults.model || "",
      });
  }, [value.worker, workers.map((w) => w.id).join(","), defaults]);
  useEffect(() => {
    let current = true;
    setModels([]);
    setError(null);
    if (selected?.online)
      rpc(value.worker, "model/list", {})
        .then((r) => {
          if (current) setModels(r.data || []);
        })
        .catch((e) => {
          if (current) setError(e);
        });
    return () => {
      current = false;
    };
  }, [value.worker, selected?.online]);
  return (
    <>
      <div className="topic-properties">
        <label>
          Worker
          <select
            aria-label="Thread agent worker"
            value={value.worker || ""}
            onChange={(e) => onChange({ worker: e.target.value, model: "" })}
          >
            <option value="">Choose a worker</option>
            {workers.map((w) => (
              <option key={w.id} value={w.id}>
                {w.name}
                {w.online ? "" : " (offline)"}
              </option>
            ))}
          </select>
        </label>
        <label>
          Model
          <select
            aria-label="Thread agent model"
            value={value.model || ""}
            onChange={(e) => onChange({ ...value, model: e.target.value })}
          >
            <option value="">Forum / worker default</option>
            {value.model &&
              !models.some((m) => (m.model || m.id) === value.model) && (
                <option value={value.model}>{value.model}</option>
              )}
            {models.map((m) => (
              <option key={m.model || m.id} value={m.model || m.id}>
                {m.displayName || m.model || m.id}
              </option>
            ))}
          </select>
        </label>
      </div>
      <p className="field-hint">
        Posting creates an agent subscribed to this topic.
      </p>
      {!workers.length && (
        <p className="info">
          Connect a worker with board-agent support to start the topic’s agent.
        </p>
      )}
      <ErrorMessage error={error} />
    </>
  );
}

export function ThreadAgentSettings() {
  const app = useApp();
  const [value, setValue] = useState(null);
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  useEffect(() => {
    board("thread_agent_defaults", {}).then(setValue).catch(setError);
  }, []);
  return (
    <section className="settings-card">
      <h2>New thread agents</h2>
      <p>
        Shared developer instructions are copied to each new thread agent.
        Existing agents keep their saved instructions.
      </p>
      <ErrorMessage error={error} />
      {value && (
        <form
          onSubmit={async (e) => {
            e.preventDefault();
            setBusy(true);
            setError(null);
            setSaved(false);
            try {
              setValue(await board("set_thread_agent_defaults", value));
              setSaved(true);
            } catch (e) {
              setError(e);
            } finally {
              setBusy(false);
            }
          }}
        >
          <label>
            Developer instructions
            <textarea
              aria-label="Thread agent instructions"
              rows={10}
              maxLength={100000}
              value={value.instructions}
              onChange={(e) => {
                setValue({ ...value, instructions: e.target.value });
                setSaved(false);
              }}
            />
          </label>
          <label>
            Default worker
            <select
              value={value.worker || ""}
              onChange={(e) =>
                setValue({ ...value, worker: e.target.value || null })
              }
            >
              <option value="">First registered worker</option>
              {app.workers.map((w) => (
                <option key={w.id} value={w.id}>
                  {w.name}
                </option>
              ))}
            </select>
          </label>
          <label>
            Default model
            <input
              value={value.model || ""}
              onChange={(e) =>
                setValue({ ...value, model: e.target.value || null })
              }
              placeholder="Worker default"
            />
          </label>
          <BusyButton type="submit" className="primary" busy={busy}>
            Save thread agent defaults
          </BusyButton>
          {saved && (
            <p className="success" role="status">
              Defaults saved for new agents.
            </p>
          )}
        </form>
      )}
    </section>
  );
}

export function ThreadAgentStatus({ state }) {
  const app = useApp();
  if (!state) return null;
  const agent = app.agents?.find((a) => a.id === state.id);
  const worker = app.workers.find((w) => w.id === state.worker);
  return (
    <p className="field-hint" role="status">
      {state.ready
        ? `Thread agent: ${agent?.name || "registered"}`
        : state.error
          ? `Thread agent pending: ${state.error}`
          : `Thread agent pending${worker && !worker.online ? " — worker offline" : ""}. Startup retries automatically.`}
    </p>
  );
}
