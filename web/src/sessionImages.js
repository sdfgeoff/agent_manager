const MAX_IMAGE_URL = 8 * 1024 * 1024;

export function safeSessionImage(url) {
  return (
    typeof url === "string" &&
    url.length <= MAX_IMAGE_URL &&
    /^data:image\/(png|jpeg|gif|webp);base64,[A-Za-z0-9+/]+={0,2}$/.test(url)
  );
}

export function sessionImages(item) {
  const blocks = [
    ...(Array.isArray(item.content) ? item.content : []),
    ...(Array.isArray(item.contentItems) ? item.contentItems : []),
    ...(Array.isArray(item.result?.content) ? item.result.content : []),
    ...(Array.isArray(item.output) ? item.output : []),
  ];
  const images = [];
  for (const block of blocks) {
    if (!block || typeof block !== "object") continue;
    let url;
    if (block.type === "image") {
      url = block.url;
      if (!url && typeof block.data === "string")
        url = `data:${block.mimeType};base64,${block.data}`;
    } else if (["inputImage", "input_image"].includes(block.type))
      url = block.imageUrl || block.image_url;
    if (safeSessionImage(url) && !images.includes(url)) images.push(url);
    if (images.length === 4) break;
  }
  return images;
}

export function sessionItemText(item) {
  // Large image payloads are already displayed separately. Keep them out of
  // pretty-printed JSON, search text and paged tool-output DOM.
  return JSON.stringify(
    item,
    function (key, value) {
      if (
        typeof value === "string" &&
        (value.startsWith("data:image/") ||
          (key === "data" && (this?.type === "image" || value.length > 1024)))
      )
        return "[Image data omitted from text]";
      return value;
    },
    2,
  );
}
