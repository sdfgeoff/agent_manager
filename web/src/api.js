import { harnessRequest } from "./harness";
const harnesses = new Map();
export class ApiError extends Error {
  constructor(message, status, retryAfterSeconds = 0) {
    super(message);
    this.status = status;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}
export const events = new EventTarget();
let authGeneration = 0;
export function newAuthScope() {
  authGeneration++;
  harnesses.clear();
}
export function authGuard() {
  const generation = authGeneration;
  return () => {
    if (generation !== authGeneration)
      throw new DOMException("Sign-in changed; action cancelled", "AbortError");
  };
}
export async function api(path, body, method, signal) {
  const generation = authGeneration;
  const response = await fetch(path, {
    method: method || (body === undefined ? "GET" : "POST"),
    headers: { "Content-Type": "application/json", "X-Agentmanager": "1" },
    credentials: "same-origin",
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  });
  const result = await response.json().catch(() => ({}));
  if (!response.ok) {
    if (
      response.status === 401 &&
      path !== "/api/login" &&
      generation === authGeneration
    )
      window.dispatchEvent(new Event("auth-lost"));
    throw new ApiError(
      result.error || `Request failed (${response.status})`,
      response.status,
      Number(response.headers.get("Retry-After")) || 0,
    );
  }
  if (path === "/api/workers" && Array.isArray(result)) {
    harnesses.clear();
    for (const worker of result) {
      if (worker.harness?.id) harnesses.set(worker.id, worker.harness);
    }
  }
  return result;
}
const reads = new Set([
  "overview",
  "agent_activity",
  "search",
  "list_reminders",
  "read_reminder",
  "read_notification",
  "list_topics",
  "read_topic",
  "list_agents",
  "list_notifications",
  "read_attachment",
  "agent_subscriptions",
  "list_subscribers",
  "list_topic_events",
]);
export const board = (op, body = {}) =>
  api(
    `/api/board/${op}`,
    reads.has(op) ? body : { requestId: crypto.randomUUID(), ...body },
  );
export async function rpc(worker, method, params = {}) {
  const request = harnessRequest(harnesses.get(worker), method, params);
  const result = await api(
    `/api/workers/${encodeURIComponent(worker)}/rpc`,
    request,
  );
  if (method === "manager/status" && result.harness?.id)
    harnesses.set(worker, result.harness);
  return result;
}
export function friendly(error) {
  const text = error?.message || String(error);
  return text.includes("active writer")
    ? "This session is open in another Codex process. Close that client before sending or changing settings."
    : text;
}
export function route() {
  const [path, search = ""] = location.hash.replace(/^#/, "").split("?");
  return {
    page: path?.replace(/^\//, "") || "topics",
    params: new URLSearchParams(search),
  };
}
export function href(page, params = {}) {
  const query = new URLSearchParams(
    Object.entries(params).filter(
      ([, v]) => v !== null && v !== undefined && v !== "",
    ),
  );
  return `#/${page}${query.size ? "?" + query : ""}`;
}
export function navigate(page, params = {}) {
  location.hash = href(page, params);
}
