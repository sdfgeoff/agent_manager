import * as THREE from "three";
import { OrbitControls } from "three/addons/controls/OrbitControls.js";
import { GLTFLoader } from "three/addons/loaders/GLTFLoader.js";
import { STLLoader } from "three/addons/loaders/STLLoader.js";
import { RoomEnvironment } from "three/addons/environments/RoomEnvironment.js";
import { attachmentUrl, companionUrl, modelFormat } from "./modelAttachment";

import { modelAnimation } from "./modelAnimation";

function disposeModel(root) {
  const resources = new Set();
  root.traverse((object) => {
    if (object.geometry) resources.add(object.geometry);
    if (object.skeleton) resources.add(object.skeleton);
    for (const material of [object.material].flat().filter(Boolean)) {
      resources.add(material);
      for (const value of Object.values(material)) {
        if (value?.isTexture) resources.add(value);
      }
    }
  });
  for (const resource of resources) {
    resource.source?.data?.close?.();
    resource.dispose();
  }
}

export async function showModel(canvas, file, files, signal, notify) {
  const response = await fetch(attachmentUrl(file), { signal });
  if (!response.ok) throw new Error("Could not download the attachment.");
  const bytes = await response.arrayBuffer();
  signal.throwIfAborted();
  const format = modelFormat(file);
  const manager = new THREE.LoadingManager();
  let resourceError;
  manager.setURLModifier((uri) => {
    if (/^data:/i.test(uri) || uri.startsWith(`blob:${location.origin}/`))
      return uri;
    try {
      return companionUrl(uri, files);
    } catch (error) {
      resourceError = error;
      throw error;
    }
  });
  manager.onError = () => {
    resourceError ??= new Error("Could not load a model resource.");
  };

  let renderer, controls, observer, environment, model, animation, visibility;
  let clips = [];
  const onVisibility = () => {
    if (document.hidden) animation?.pause();
  };
  const cleanup = () => {
    document.removeEventListener("visibilitychange", onVisibility);
    visibility?.disconnect();
    animation?.dispose();
    manager.abort();
    observer?.disconnect();
    controls?.dispose();
    if (model) disposeModel(model);
    environment?.dispose();
    renderer?.dispose();
    renderer?.forceContextLoss();
  };
  signal.addEventListener("abort", cleanup, { once: true });
  try {
    if (format === "stl") {
      const geometry = new STLLoader().parse(bytes);
      model = new THREE.Mesh(
        geometry,
        new THREE.MeshStandardMaterial({
          color: 0xb8c9d1,
          side: THREE.DoubleSide,
        }),
      );
    } else if (format === "step") {
      const { importStep } = await import("./stepImport");
      signal.throwIfAborted();
      const meshes = await importStep(bytes, signal);
      model = new THREE.Group();
      for (const part of meshes) {
        const geometry = new THREE.BufferGeometry();
        geometry.setAttribute(
          "position",
          new THREE.BufferAttribute(part.position, 3),
        );
        geometry.setIndex(new THREE.BufferAttribute(part.index, 1));
        if (part.normal)
          geometry.setAttribute(
            "normal",
            new THREE.BufferAttribute(part.normal, 3),
          );
        else geometry.computeVertexNormals();
        const material = (color) =>
          new THREE.MeshStandardMaterial({
            color:
              Array.isArray(color) &&
              color.length === 3 &&
              color.every((v) => Number.isFinite(v) && v >= 0 && v <= 1)
                ? new THREE.Color().setRGB(...color, THREE.SRGBColorSpace)
                : 0xb8c9d1,
            side: THREE.DoubleSide,
          });
        const materials = [material(part.color)];
        const colors = new Map();
        if (part.faces?.length) {
          for (const face of part.faces) {
            const start = face.first * 3,
              count = (face.last - face.first + 1) * 3;
            if (
              !Number.isInteger(start) ||
              !Number.isInteger(count) ||
              start < 0 ||
              count < 0 ||
              start + count > part.index.length
            )
              throw new Error(
                "The STEP importer returned invalid face geometry.",
              );
            let index = 0;
            if (face.color) {
              const key = face.color.join(",");
              if (!colors.has(key) && materials.length < 256) {
                colors.set(key, materials.length);
                materials.push(material(face.color));
              }
              index = colors.get(key) || 0;
            }
            const previous = geometry.groups.at(-1);
            if (
              previous?.materialIndex === index &&
              previous.start + previous.count === start
            )
              previous.count += count;
            else geometry.addGroup(start, count, index);
          }
        }
        if (geometry.groups.length > 2000) {
          geometry.clearGroups();
          for (const extra of materials.splice(1)) extra.dispose();
        }
        const mesh = new THREE.Mesh(
          geometry,
          geometry.groups.length ? materials : materials[0],
        );
        mesh.name = part.name || "STEP part";
        model.add(mesh);
      }
    } else {
      const gltf = await new GLTFLoader(manager).parseAsync(bytes, "");
      model = gltf.scene;
      clips = gltf.animations.filter(
        (clip) => Number.isFinite(clip.duration) && clip.duration > 0,
      );
    }
    if (signal.aborted) {
      disposeModel(model);
      signal.throwIfAborted();
    }
    if (resourceError) throw resourceError;
    const bounds = new THREE.Box3().setFromObject(model, true);
    const sphere = bounds.getBoundingSphere(new THREE.Sphere());
    if (!(sphere.radius > 0 && Number.isFinite(sphere.radius)))
      throw new Error("The file has no viewable geometry.");
    const scene = new THREE.Scene();
    scene.background = new THREE.Color(0x20282d);
    scene.add(model);
    renderer = new THREE.WebGLRenderer({ canvas, antialias: true });
    renderer.setPixelRatio(Math.min(devicePixelRatio, 2));
    const room = new RoomEnvironment();
    const generator = new THREE.PMREMGenerator(renderer);
    try {
      environment = generator.fromScene(room);
    } finally {
      room.dispose();
      generator.dispose();
    }
    scene.environment = environment.texture;
    const camera = new THREE.PerspectiveCamera(
      40,
      1,
      sphere.radius / 100,
      sphere.radius * 100,
    );
    if (["stl", "step"].includes(format)) camera.up.set(0, 0, 1);
    controls = new OrbitControls(camera, canvas);
    controls.target.copy(sphere.center);
    controls.minDistance = sphere.radius * 0.03;
    controls.maxDistance = sphere.radius * 30;
    const render = () => renderer.render(scene, camera);
    const resize = () => {
      const { width, height } = canvas.getBoundingClientRect();
      if (!width || !height) return;
      renderer.setSize(width, height, false);
      camera.aspect = width / height;
      camera.updateProjectionMatrix();
      render();
    };
    const { width, height } = canvas.getBoundingClientRect();
    const halfAngle = Math.atan(
      Math.tan(THREE.MathUtils.degToRad(20)) * Math.min(1, width / height),
    );
    camera.position
      .set(1, ["stl", "step"].includes(format) ? -1.4 : 0.7, 1)
      .normalize()
      .multiplyScalar((1.1 * sphere.radius) / Math.sin(halfAngle))
      .add(sphere.center);
    controls.update();
    controls.addEventListener("change", render);
    observer = new ResizeObserver(resize);
    observer.observe(canvas);
    resize();
    if (clips.length) {
      animation = modelAnimation(model, clips, render, notify);
      document.addEventListener("visibilitychange", onVisibility);
      visibility = new IntersectionObserver(([entry]) => {
        if (!entry.isIntersecting) animation.pause();
      });
      visibility.observe(canvas);
    }
    return animation;
  } catch (error) {
    signal.removeEventListener("abort", cleanup);
    if (!signal.aborted) cleanup();
    throw resourceError ?? error;
  }
}
