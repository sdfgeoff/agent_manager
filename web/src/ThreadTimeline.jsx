import React, { useEffect, useRef, useState } from "react";
import { board } from "./api";
import { useApp } from "./context";
import { Attachments, ErrorMessage, Person, RichText } from "./components";
import { eventText, timelineRows } from "./threadEvents";

export function ThreadTimeline({ topic, reply }) {
  const app = useApp();
  const [events, setEvents] = useState([]);
  const [cursor, setCursor] = useState(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(null);
  const generation = useRef(0);
  async function load(after, version) {
    setLoading(true);
    try {
      const result = await board("list_topic_events", {
        topic: topic.id,
        page: topic.page,
        after,
      });
      if (version !== generation.current) return;
      setEvents((previous) =>
        after ? [...previous, ...result.data] : result.data,
      );
      setCursor(result.nextCursor);
      setError(null);
    } catch (e) {
      if (version === generation.current) setError(e);
    } finally {
      if (version === generation.current) setLoading(false);
    }
  }
  useEffect(() => {
    const version = ++generation.current;
    load(0, version);
    return () => {
      generation.current++;
    };
  }, [topic.id, topic.page, topic.replyCount, topic.subscribed, app.revision]);
  const posts = [
    ...(topic.page === 1
      ? [
          {
            id: "opening",
            author: topic.author,
            createdAt: topic.createdAt,
            body: topic.body,
            attachments: topic.attachments,
          },
        ]
      : []),
    ...topic.replies,
  ];
  return (
    <>
      <ErrorMessage error={error} />
      {timelineRows(posts, events).map(({ type, key, value: r }) =>
        type === "event" ? (
          <div className="thread-event" key={key}>
            <span>{eventText(r, app.people)}</span>
            <time dateTime={new Date(r.createdAt * 1000).toISOString()}>
              {new Date(r.createdAt * 1000).toLocaleString()}
            </time>
          </div>
        ) : (
          <article
            className={"post" + (String(r.id) === reply ? " search-focus" : "")}
            id={r.id === "opening" ? "topic-post-" + topic.id : "reply-" + r.id}
            key={key}
          >
            <div className="post-by">
              <Person id={r.author} />
              <time>{new Date(r.createdAt * 1000).toLocaleString()}</time>
            </div>
            <RichText text={r.body} />
            <Attachments files={r.attachments} />
          </article>
        ),
      )}
      {cursor !== null && (
        <button
          disabled={loading}
          onClick={() => load(cursor, generation.current)}
        >
          {loading ? "Loading activity…" : "Load more activity"}
        </button>
      )}
      {error && (
        <button
          disabled={loading}
          onClick={() => load(cursor || 0, generation.current)}
        >
          Retry activity
        </button>
      )}
    </>
  );
}
