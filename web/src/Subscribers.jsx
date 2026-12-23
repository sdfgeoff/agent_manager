import React, { useEffect, useState } from "react";
import { board } from "./api";
import { useApp } from "./context";
import { Avatar, ErrorMessage, Modal } from "./components";

export function Subscribers({ kind, target, subscribed }) {
  const app = useApp();
  const [people, setPeople] = useState(null);
  const [error, setError] = useState(null);
  const [open, setOpen] = useState(false);
  const channelSubscribed = app.channels.find(
    (c) => c.id === target,
  )?.subscribed;
  useEffect(() => {
    let current = true;
    board("list_subscribers", { kind, target }).then(
      (result) => {
        if (current) {
          setPeople(result.data);
          setError(null);
        }
      },
      (e) => {
        if (current) setError(e);
      },
    );
    return () => {
      current = false;
    };
  }, [kind, target, app.revision, subscribed, channelSubscribed]);
  const person = (p) => app.people.find((entry) => entry.id === p.id) || p;
  return (
    <>
      <button
        type="button"
        className="subscribers-button"
        onClick={() => setOpen(true)}
        aria-haspopup="dialog"
      >
        {people && (
          <span className="subscriber-faces" aria-hidden="true">
            {people.slice(0, 3).map((p) => (
              <Avatar key={p.id} person={person(p)} small />
            ))}
            {people.length > 3 && (
              <span className="subscriber-overflow">+{people.length - 3}</span>
            )}
          </span>
        )}
        <span>
          {people
            ? `${people.length} subscriber${people.length === 1 ? "" : "s"}`
            : error
              ? "Subscribers unavailable"
              : "Subscribers…"}
        </span>
      </button>
      {open && (
        <Modal title="Subscribers" onClose={() => setOpen(false)}>
          <p className="muted">
            {kind === "channel"
              ? "These subscribers receive notifications about new threads in this channel."
              : "These subscribers receive notifications about activity in this thread."}
          </p>
          <ErrorMessage error={error} />
          {!people && !error && <p>Loading subscribers…</p>}
          {people?.length === 0 && <p>No subscribers yet.</p>}
          <ul className="subscriber-list">
            {people?.map((p) => (
              <li key={p.id}>
                <Avatar person={person(p)} />
                <div>
                  <strong>{p.name}</strong>
                  <span className="muted">
                    @{p.handle} · {p.kind === "agent" ? "Agent" : "Human"}
                  </span>
                </div>
              </li>
            ))}
          </ul>
        </Modal>
      )}
    </>
  );
}
