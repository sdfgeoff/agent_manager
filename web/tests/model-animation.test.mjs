import test from "node:test";
import assert from "node:assert/strict";
import { AnimationClip, NumberKeyframeTrack, Object3D } from "three";
import { modelAnimation } from "../src/modelAnimation.js";

test("scrubbing poses the model at either endpoint and switching clips restores other tracks", (t) => {
  const previous = globalThis.cancelAnimationFrame;
  globalThis.cancelAnimationFrame = () => {};
  t.after(() => {
    if (previous) globalThis.cancelAnimationFrame = previous;
    else delete globalThis.cancelAnimationFrame;
  });
  const root = new Object3D();
  const clips = ["x", "y"].map(
    (axis) =>
      new AnimationClip(axis, 2, [
        new NumberKeyframeTrack(`.position[${axis}]`, [0, 2], [0, 4]),
      ]),
  );
  let state;
  const player = modelAnimation(
    root,
    clips,
    () => {},
    (next) => (state = next),
  );
  player.seek(2);
  assert.equal(root.position.x, 4);
  player.seek(0.5);
  assert.equal(root.position.x, 1);
  player.select(1);
  assert.equal(root.position.x, 0);
  assert.deepEqual(state, { index: 1, time: 0, playing: false });
  player.seek(1);
  assert.equal(root.position.y, 2);
  player.dispose();
  assert.equal(root.position.y, 0);
});
