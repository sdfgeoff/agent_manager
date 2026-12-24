import test from "node:test";
import assert from "node:assert/strict";
import { eventText, timelineRows } from "../src/threadEvents.js";

test("activity follows its post even when timestamps match, without becoming a post", () => {
  const posts = [{id:"opening"}, {id:42}];
  const events = [{id:3,afterReply:42}, {id:1,afterReply:0}, {id:2,afterReply:42}];
  const rows=timelineRows(posts,events);
  assert.deepEqual(rows.map(r=>r.key),["post-opening","event-1","post-42","event-2","event-3"]);
  assert.equal(rows.filter(r=>r.type==="post").length,2);
  assert.deepEqual(timelineRows([{id:42}],events).map(r=>r.key),["post-42","event-2","event-3"]);
});

test("event labels show the change without reasons and retain unknown actor identities", () => {
 const people=[{id:"a",name:"Alice"},{id:"b",name:"Bob"}];
 assert.equal(eventText({kind:"subscribed",actor:"a"},people),"Alice subscribed");
 assert.equal(eventText({kind:"unsubscribed",actor:"removed"},people),"removed unsubscribed");
 assert.equal(eventText({kind:"status",actor:"a",from:"working",to:"done"},people),"Alice changed status: working → done");
 assert.equal(eventText({kind:"assignee",actor:"a",from:null,to:"b"},people),"Alice changed assignee: Unassigned → Bob");
 assert.equal(eventText({kind:"title",actor:"a",from:"Old",to:"New"},people),"Alice renamed the thread: “Old” → “New”");
});
