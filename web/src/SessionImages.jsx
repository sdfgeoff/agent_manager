import React, { useState } from "react";
import { rpc } from "./api";
import { Modal, ErrorMessage } from "./components";
import { safeSessionImage, sessionImages } from "./sessionImages";

export default function SessionImages({ item, worker, threadId, canRecover }) {
  const embedded = sessionImages(item);
  const [recovered, setRecovered] = useState([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  const [selected, setSelected] = useState(null);
  const images = embedded.length ? embedded : recovered;
  const local = item.type === "imageView";
  async function load() {
    setBusy(true);
    setError(null);
    try {
      const result = await rpc(worker, "manager/session/images", {
        threadId,
        itemId: item.id,
      });
      const urls = (result.images || []).filter(safeSessionImage).slice(0, 4);
      if (!urls.length) throw new Error("No supported image was retained.");
      setRecovered(urls);
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  }
  if (!local && !images.length) {
    const hasImage = [
      item.content,
      item.contentItems,
      item.result?.content,
      item.output,
    ]
      .filter(Array.isArray)
      .flat()
      .some((block) =>
        ["image", "localImage", "inputImage", "input_image"].includes(
          block?.type,
        ),
      );
    return hasImage ? (
      <p className="muted">Image data is unavailable for preview.</p>
    ) : null;
  }
  return (
    <div className="session-images">
      {local && (
        <div className="muted session-image-label">
          Viewed image{item.path ? ` · ${item.path}` : ""}
        </div>
      )}
      {!images.length &&
        local &&
        (canRecover ? (
          <button type="button" disabled={busy} onClick={load}>
            {busy ? "Loading recorded image…" : "Load recorded image"}
          </button>
        ) : (
          <p className="muted">Local image previews await a worker update.</p>
        ))}
      <ErrorMessage error={error} />
      {!!recovered.length && (
        <div className="muted">Images retained in this view’s tool result</div>
      )}
      <div className="session-image-grid">
        {images.map((url, index) => (
          <button
            className="session-image-preview"
            type="button"
            key={index}
            onClick={() => setSelected(url)}
            aria-label={`Enlarge session image ${index + 1}`}
          >
            <img
              src={url}
              alt={`Session image ${index + 1}`}
              loading="lazy"
              decoding="async"
            />
          </button>
        ))}
      </div>
      {selected && (
        <Modal title="Session image" onClose={() => setSelected(null)}>
          <img
            className="session-image-full"
            src={selected}
            alt="Session image"
          />
        </Modal>
      )}
    </div>
  );
}
