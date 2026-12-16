// One browser compatibility boundary: session views use the stable v1 records;
// new workers receive typed operations and qualified references. Old workers
// continue to receive their existing RPCs.
const operations = {
  "model/list": "list_models",
  "thread/start": "create_session",
  "thread/resume": "resume_session",
  "thread/read": "read_session",
  "manager/list": "list_sessions",
  "thread/list": "list_sessions",
  "thread/turns/list": "read_turns",
  "thread/items/list": "read_items",
  "thread/name/set": "rename_session",
  "thread/archive": "archive_session",
  "thread/unarchive": "unarchive_session",
  "thread/fork": "fork_session",
  "turn/start": "start_turn",
  "turn/steer": "steer_turn",
  "turn/interrupt": "interrupt_turn",
  "thread/goal/get": "get_goal",
  "thread/goal/set": "set_goal",
  "thread/goal/clear": "clear_goal",
  "account/read": "read_account",
  "account/rateLimits/read": "read_rate_limits",
};
export function harnessRequest(harness, method, params) {
  if (!harness?.id) return { method, params };
  if (method === "manager/respond")
    return { method: "manager/respond_to_approval", params };
  const operation = operations[method];
  if (!operation) return { method, params };
  const { threadId, ...rest } = params;
  return {
    method: "manager/harness/call",
    params: {
      operation,
      ...(threadId ? { session: { harness: harness.id, id: threadId } } : {}),
      params: rest,
    },
  };
}

export function reasoningEfforts(harness, models, selected) {
  const fallback = harness?.reasoningEfforts ?? [
    "low",
    "medium",
    "high",
    "xhigh",
  ];
  const model = models.find((m) =>
    selected ? m.model === selected || m.id === selected : m.isDefault,
  );
  if (!Array.isArray(model?.supportedReasoningEfforts)) return fallback;
  const advertised = model.supportedReasoningEfforts.map(
    (e) => e.reasoningEffort,
  );
  return harness?.modelReasoningEfforts
    ? advertised
    : fallback.filter((e) => advertised.includes(e));
}
