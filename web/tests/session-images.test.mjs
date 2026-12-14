import test from "node:test";
import assert from "node:assert/strict";
import { safeSessionImage, sessionImages, sessionItemText } from "../src/sessionImages.js";

const png = "data:image/png;base64,aGVsbG8=";
test("recorded raster images render across MCP, dynamic tools and user messages", () => {
  assert.deepEqual(sessionImages({ result: { content: [{ type: "image", mimeType: "image/png", data: "aGVsbG8=" }] } }), [png]);
  assert.deepEqual(sessionImages({ contentItems: [{ type: "inputImage", imageUrl: png }] }), [png]);
  assert.deepEqual(sessionImages({ content: [{ type: "image", url: png }] }), [png]);
  assert.deepEqual(sessionImages({ output: [{ type: "input_image", image_url: png }] }), [png]);
});
test("session previews never load remote, local or active document URLs", () => {
  for (const url of ["https://example.com/private.png", "file:///tmp/secret.png", "javascript:alert(1)", "data:image/svg+xml;base64,PHN2Zz4=", "data:text/html;base64,PHN2Zz4=", png + "\" onerror=\"alert(1)", "data:image/png;base64," + "a".repeat(9 * 1024 * 1024)])
    assert.equal(safeSessionImage(url), false);
  assert.deepEqual(sessionImages({ content: [{ type: "image", url: "https://example.com/tracker" }] }), []);
});
test("image payloads stay out of expanded tool JSON and previews remain bounded", () => {
  const item = { contentItems: [{ type: "inputImage", imageUrl: png }], text: "Useful text" };
  assert.ok(!sessionItemText(item).includes("aGVsbG8="));
  assert.ok(sessionItemText(item).includes("Useful text"));
  const urls = Array.from({ length: 20 }, (_, i) => `data:image/png;base64,YQ${String.fromCharCode(65 + i)}=`);
  assert.equal(sessionImages({ content: urls.map(url => ({ type: "image", url })) }).length, 4);
});
