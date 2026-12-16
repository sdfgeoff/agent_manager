import importerUrl from "occt-import-js/dist/occt-import-js.js?url";
import wasmUrl from "occt-import-js/dist/occt-import-js.wasm?url";

let wasmBinary;

export async function importStep(bytes, signal) {
  signal.throwIfAborted();
  if (bytes.byteLength > 10 * 1024 * 1024)
    throw new Error(
      "STEP previews support files up to 10 MB. Download the original to open it in CAD.",
    );
  if (!wasmBinary) {
    const response = await fetch(wasmUrl, { signal });
    if (!response.ok) throw new Error("Could not download the CAD importer.");
    wasmBinary = await response.arrayBuffer();
  }
  signal.throwIfAborted();
  const worker = new Worker(new URL("./stepWorker.js", import.meta.url));
  return new Promise((resolve, reject) => {
    const finish = (error, result) => {
      clearTimeout(timer);
      signal.removeEventListener("abort", abort);
      worker.terminate();
      if (error) reject(error);
      else resolve(result);
    };
    const abort = () =>
      finish(new DOMException("Preview closed", "AbortError"));
    const timer = setTimeout(
      () =>
        finish(
          new Error(
            "STEP conversion took too long. Download the original to open it in CAD.",
          ),
        ),
      30000,
    );
    signal.addEventListener("abort", abort, { once: true });
    worker.onerror = () =>
      finish(
        new Error("The STEP importer could not start or ran out of memory."),
      );
    worker.onmessage = ({ data }) => {
      if (data.error) finish(new Error(data.error));
      else finish(null, data.meshes);
    };
    worker.postMessage({ bytes, importerUrl, wasmUrl, wasmBinary }, [bytes]);
  });
}
