export function eventText(event, people) {
  const name = (id) =>
    people.find((person) => person.id === id)?.name || id || "Unassigned";
  const actor = name(event.actor);
  switch (event.kind) {
    case "subscribed":
      return `${actor} subscribed`;
    case "unsubscribed":
      return `${actor} unsubscribed`;
    case "status":
      return `${actor} changed status: ${event.from} → ${event.to}`;
    case "assignee":
      return `${actor} changed assignee: ${name(event.from)} → ${name(event.to)}`;
    case "title":
      return `${actor} renamed the thread: “${event.from}” → “${event.to}”`;
    default:
      return `${actor} updated the thread`;
  }
}

export function timelineRows(posts, events) {
  const grouped = new Map();
  for (const event of events) {
    const group = grouped.get(event.afterReply) || [];
    group.push(event);
    grouped.set(event.afterReply, group);
  }
  return posts.flatMap((post) => [
    { type: "post", key: `post-${post.id}`, value: post },
    ...(grouped.get(post.id === "opening" ? 0 : post.id) || [])
      .sort((a, b) => a.id - b.id)
      .map((event) => ({
        type: "event",
        key: `event-${event.id}`,
        value: event,
      })),
  ]);
}
