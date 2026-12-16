// Classic worker: load the upstream importer unchanged as a separate asset.
self.onmessage = async ({ data }) => {
  try {
    for (const url of [data.importerUrl, data.wasmUrl])
      if (new URL(url, self.location.href).origin !== self.location.origin)
        throw new Error("CAD importer assets must be hosted on this site.");
    importScripts(data.importerUrl);
    const occt = await occtimportjs({
      locateFile: () => data.wasmUrl,
      wasmBinary: new Uint8Array(data.wasmBinary),
    });
    const result = occt.ReadStepFile(new Uint8Array(data.bytes), {
      linearUnit: "millimeter",
      linearDeflectionType: "bounding_box_ratio",
      linearDeflection: 0.001,
      angularDeflection: 0.5,
    });
    if (!result.success || !result.meshes?.length)
      throw new Error(
        "The STEP file contains no readable solid or surface geometry.",
      );
    let triangles = 0;
    let vertices = 0;
    let faces = 0;
    const transfers = [];
    const meshes = result.meshes.map((mesh) => {
      triangles += mesh.index.array.length / 3;
      vertices += mesh.attributes.position.array.length / 3;
      faces += mesh.brep_faces?.length || 0;
      if (triangles > 500000 || vertices > 1500000 || faces > 20000)
        throw new Error(
          "This STEP model is too detailed for the preview. Download the original to open it in CAD.",
        );
      const position = new Float32Array(mesh.attributes.position.array);
      const index = new Uint32Array(mesh.index.array);
      const normal = mesh.attributes.normal
        ? new Float32Array(mesh.attributes.normal.array)
        : null;
      transfers.push(position.buffer, index.buffer);
      if (normal) transfers.push(normal.buffer);
      return {
        name: mesh.name,
        color: mesh.color,
        faces: mesh.brep_faces,
        position,
        index,
        normal,
      };
    });
    self.postMessage({ meshes }, transfers);
  } catch (error) {
    self.postMessage({
      error: error.message || "The STEP file could not be converted.",
    });
  }
};
