export function attachmentUrl(file) {
  return `/api/attachments/${encodeURIComponent(file.id)}`;
}

export function modelFormat(file) {
  const ext = /\.(glb|gltf|stl|step|stp)$/i.exec(file.name)?.[1].toLowerCase();
  if (ext) return ext === "stp" ? "step" : ext;
  switch (file.mime) {
    case "model/gltf-binary":
      return "glb";
    case "model/gltf+json":
      return "gltf";
    case "model/stl":
      return "stl";
    case "model/step":
    case "application/step":
    case "application/x-step":
      return "step";
  }
}

// Uploads have flat filenames. Resolve companion files only within this post.
export function companionUrl(uri, files) {
  if (/^(?:[a-z][a-z0-9+.-]*:|[/\\])/i.test(uri)) {
    throw new Error("External model resources are unsupported.");
  }
  const name = decodeURIComponent(uri.split(/[?#]/)[0]).split("/").pop();
  const matches = files.filter((file) => file.name === name);
  if (matches.length !== 1)
    throw new Error(
      `Attach one companion file named “${name}” to this post, or export a self-contained GLB.`,
    );
  return attachmentUrl(matches[0]);
}
