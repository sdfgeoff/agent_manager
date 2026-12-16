import test from "node:test";
import assert from "node:assert/strict";
import { harnessRequest, reasoningEfforts } from "../src/harness.js";
test("mixed old/new workers keep RPC compatibility while new sessions carry harness identity", () => {
  const params = { threadId: "native/opaque:1", input: [{ type: "text", text: "Continue" }] };
  assert.deepEqual(harnessRequest(null, "turn/start", params), { method: "turn/start", params });
  assert.deepEqual(harnessRequest({ id: "other" }, "turn/start", params), {
    method: "manager/harness/call",
    params: { operation: "start_turn", session: { harness: "other", id: "native/opaque:1" }, params: { input: params.input } },
  });
  assert.equal(params.threadId, "native/opaque:1", "routing must not mutate caller state");
  assert.deepEqual(harnessRequest({ id: "other" }, "manager/respond", { requestId: 7, result: { decision: "accept" } }), {
    method: "manager/respond_to_approval", params: { requestId: 7, result: { decision: "accept" } },
  });
  assert.deepEqual(harnessRequest({ id: "other" }, "manager/status", {}), { method: "manager/status", params: {} });
});

test("reasoning efforts follow the selected model and worker capabilities", () => {
  const models = [
    { id: "a", isDefault: true, supportedReasoningEfforts: [{reasoningEffort:"low"}] },
    { id: "b", supportedReasoningEfforts: [{reasoningEffort:"persistent"}] },
  ];
  const worker = {modelReasoningEfforts:true, reasoningEfforts:["low"]};
  assert.deepEqual(reasoningEfforts(worker, models, "b"), ["persistent"]);
  assert.deepEqual(reasoningEfforts(worker, models, ""), ["low"]);
  assert.deepEqual(reasoningEfforts({reasoningEfforts:["low"]}, models, "b"), []);
});
