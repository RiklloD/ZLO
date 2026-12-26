// Default budgets used only as a fallback when the session has not yet
// resolved the server contract. They mirror `MAX_INLINE_*` in
// `crates/ironclaw_assistant/src/product_surface_inbound.rs`; the server still
// re-validates, so a drift here only changes how early the UX warns.
export const FALLBACK_ATTACHMENT_LIMITS = {
  accept: [],
  chunkBytes: 0,
  maxCount: 10,
  maxFileBytes: 10 * 1024 * 1024,
  maxTotalBytes: 10 * 1024 * 1024,
};

export function attachmentKindFromMime(mime) {
  const normalized = (mime || "").toLowerCase();
  if (normalized.startsWith("image/")) return "image";
  if (normalized.startsWith("audio/")) return "audio";
  if (normalized.startsWith("video/")) return "video";
  if (
    normalized.startsWith("application/") ||
    normalized.startsWith("text/")
  ) {
    return "document";
  }
  return "other";
}

// How the preview modal should render an attachment, derived from its MIME
// type (a "document" may be a PDF, CSV, or another application format).
// Each mode maps to a CSP-allowed representation:
//   image    → <img src=data:>           (img-src 'self' data:)
//   audio    → <audio src=data:>         (media-src 'self' data:)
//   video    → <video src=data:>         (media-src 'self' data:)
//   pdf      → <iframe src=blob:>        (frame-src 'self' blob:)
//   text     → fetched text in <pre>     (no media src needed)
//   download → metadata + download link  (binary we won't render inline)
export function attachmentPreviewMode(mime) {
  const normalized = (mime || "").toLowerCase();
  if (normalized.startsWith("image/")) return "image";
  if (normalized.startsWith("audio/")) return "audio";
  if (normalized.startsWith("video/")) return "video";
  if (normalized === "application/pdf") return "pdf";
  if (isTextLikeMime(normalized)) return "text";
  return "download";
}

// Text-renderable MIME types: anything `text/*` plus the common structured
// text formats that are not served as `text/*` (JSON/XML and their `+json` /
// `+xml` suffixes, CSV).
function isTextLikeMime(normalized) {
  return (
    normalized.startsWith("text/") ||
    normalized === "application/json" ||
    normalized === "application/xml" ||
    normalized === "application/csv" ||
    normalized.endsWith("+json") ||
    normalized.endsWith("+xml")
  );
}

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const rounded = value >= 10 || Number.isInteger(value)
    ? Math.round(value)
    : Math.round(value * 10) / 10;
  return `${rounded} ${units[unit]}`;
}

// Keep FileReader and input validation out of the initial chat bundle.
export async function stageFiles(...args: Parameters<typeof import("./attachment-staging").stageFiles>) {
  return (await import("./attachment-staging")).stageFiles(...args);
}

// sendMessage replaces pending transfers with scoped handles before encoding.
export function toWireAttachment(att) {
  return {
    mime_type: att.mimeType,
    filename: att.filename,
    ...(att.transfer ? { transfer: att.transfer } : { data_base64: att.dataBase64 }),
  };
}

// Map a staged attachment into the in-thread render shape used by
// `MessageBubble` (so an optimistic message shows cards/thumbnails
// immediately, matching what the timeline projection later returns).
export function toRenderAttachment(att) {
  return {
    id: att.id,
    filename: att.filename,
    mime_type: att.mimeType,
    kind: att.kind,
    size_label: att.sizeLabel,
    preview_url: att.previewUrl,
  };
}
