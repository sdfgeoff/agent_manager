import assert from "node:assert/strict";
import test from "node:test";
import { companionUrl, modelFormat } from "../src/modelAttachment.js";

test("model uploads can be identified by filename or MIME type", () => {
  assert.equal(
    modelFormat({ name: "part.GLB", mime: "application/octet-stream" }),
    "glb",
  );
  assert.equal(modelFormat({ name: "part", mime: "model/stl" }), "stl");
  for (const name of ["lid.STEP", "assembly.StP"])
    assert.equal(modelFormat({ name, mime: "application/octet-stream" }), "step");
  assert.equal(modelFormat({ name: "part", mime: "application/step" }), "step");
  assert.equal(
    modelFormat({ name: "notes.txt", mime: "text/plain" }),
    undefined,
  );
});

test("only uniquely named companion attachments resolve", () => {
  const file = { name: "paint swatch.png", id: "123" };
  assert.equal(
    companionUrl("textures/paint%20swatch.png", [file]),
    "/api/attachments/123",
  );
  assert.throws(() => companionUrl("paint%20swatch.png", []), /companion/);
  assert.throws(
    () => companionUrl("paint%20swatch.png", [file, file]),
    /companion/,
  );
  assert.throws(
    () => companionUrl("https://example.com/paint%20swatch.png", [file]),
    /External/,
  );
});
