import { AnimationMixer, LoopOnce } from "three";

export function modelAnimation(root, clips, render, notify) {
  const mixer = new AnimationMixer(root);
  let action,
    index,
    frame,
    previous,
    playing = false,
    speed = 1;
  const report = () => notify({ index, time: action.time, playing });
  function pose(time) {
    action.time = Math.max(0, Math.min(time, clips[index].duration));
    mixer.update(0);
    render();
  }
  function pause() {
    cancelAnimationFrame(frame);
    playing = false;
    report();
  }
  function tick(now) {
    pose(action.time + ((now - previous) / 1000) * speed);
    previous = now;
    if (action.time >= clips[index].duration) pause();
    else {
      report();
      frame = requestAnimationFrame(tick);
    }
  }
  function select(i) {
    cancelAnimationFrame(frame);
    playing = false;
    action?.stop();
    index = i;
    action = mixer.clipAction(clips[i]);
    action.setLoop(LoopOnce, 1);
    action.clampWhenFinished = true;
    action.play();
    action.paused = true;
    pose(0);
    report();
  }
  select(0);
  return {
    clips: clips.map(({ name, duration }, i) => ({
      name: name || `Clip ${i + 1}`,
      duration,
    })),
    select,
    pause,
    seek(time) {
      pose(time);
      pause();
    },
    setSpeed(value) {
      speed = value;
    },
    play() {
      if (playing) return;
      if (action.time >= clips[index].duration) pose(0);
      previous = performance.now();
      playing = true;
      report();
      frame = requestAnimationFrame(tick);
    },
    dispose() {
      cancelAnimationFrame(frame);
      mixer.stopAllAction();
      mixer.uncacheRoot(root);
    },
  };
}
