// Keep files local to the draft until the destination thread is known.
// Larger and unrecognized files use the authenticated thread upload route
// when advertised. Inline files retain the existing format and byte budgets.
import { ATTACHMENT_CHUNK_BYTES, clientActionId } from "../../../lib/api";
import { attachmentKindFromMime, FALLBACK_ATTACHMENT_LIMITS, formatBytes } from "./attachments";

let stagedSeq = 0;

// `accept` token matching, mirroring the browser's native file-input
// semantics: `image/*` / `audio/*` wildcards, exact MIME tokens, and
// `.ext` tokens matched against the filename. An empty accept list (e.g.
// the fallback before the session resolves) accepts everything and defers
// entirely to the server.
export function isAcceptedFile(file, accept) {
  if (!accept || accept.length === 0) return true;
  const mime = (file.type || "").toLowerCase();
  const name = (file.name || "").toLowerCase();
  return accept.some((token) => {
    const t = token.trim().toLowerCase();
    if (!t) return false;
    if (t === "*/*" || t === "*") return true;
    if (t.endsWith("/*")) return mime.startsWith(t.slice(0, -1));
    if (t.startsWith(".")) return name.endsWith(t);
    return mime === t;
  });
}

function readAsDataUrl(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      // `readAsDataURL` yields a string; guard the contract so a non-string /
      // null result rejects here (surfaced as `chat.attachmentReadFailed`)
      // rather than crashing `splitDataUrl`'s `.indexOf` downstream.
      if (typeof reader.result === "string") {
        resolve(reader.result);
      } else {
        reject(new Error("file read produced no data URL"));
      }
    };
    reader.onerror = () => reject(reader.error || new Error("file read failed"));
    reader.readAsDataURL(file);
  });
}

// Split a `data:` URL into its MIME type and base64 payload. FileReader
// emits `data:<mime>;base64,<payload>`; an empty/typeless file yields
// `data:;base64,...`, so we fall back to the File's own `type`.
function splitDataUrl(dataUrl, fallbackMime) {
  const comma = dataUrl.indexOf(",");
  if (comma < 0) return { mime: fallbackMime || "", base64: "" };
  const header = dataUrl.slice(0, comma);
  const base64 = dataUrl.slice(comma + 1);
  const match = header.match(/^data:([^;]*)/);
  const mime = (match && match[1]) || fallbackMime || "";
  return { mime, base64 };
}

/**
 * Stage a list of `File`s against the attachment contract.
 *
 * Returns `{ staged, errors }`:
 * - `staged`: array of `{ id, filename, mimeType, kind, sizeBytes, sizeLabel,
 *   previewUrl }` with inline dataBase64 or a pending file transfer.
 * - `errors`: i18n message keys (with params) for files that were rejected,
 *   so the caller can surface a single combined notice.
 *
 * `existing` is the already-staged list so count/total budgets account for
 * what is already attached.
 */
export async function stageFiles(files, { limits, existing = [], t }) {
  const cfg = limits || FALLBACK_ATTACHMENT_LIMITS;
  const staged = [];
  const errors = [];
  let count = existing.length;
  let total = existing.reduce((sum, att) => sum + (att.transfer ? 0 : att.sizeBytes || 0), 0);

  for (const file of files) {
    if (count >= cfg.maxCount) {
      errors.push(t("chat.attachmentTooMany", { max: cfg.maxCount }));
      break;
    }
    const accepted = isAcceptedFile(file, cfg.accept);
    if (
      cfg.chunkBytes === ATTACHMENT_CHUNK_BYTES &&
      (!accepted || !file.type || file.size === 0 ||
        file.size > Math.min(1024 * 1024, cfg.maxFileBytes) ||
        total + file.size > cfg.maxTotalBytes)
    ) {
      const mimeType = accepted && file.type ? file.type : "application/octet-stream";
      staged.push({
        id: `staged-${stagedSeq++}`,
        filename: file.name || t("common.attachment"),
        mimeType,
        kind: attachmentKindFromMime(mimeType),
        sizeBytes: file.size,
        sizeLabel: formatBytes(file.size),
        previewUrl: null,
        transfer: { file, id: clientActionId() },
      });
      count += 1;
      continue;
    }
    if (!accepted) {
      errors.push(
        t("chat.attachmentUnsupportedType", { name: file.name || "file" }),
      );
      continue;
    }
    if (file.size > cfg.maxFileBytes) {
      errors.push(
        t("chat.attachmentTooLarge", {
          name: file.name || "file",
          max: formatBytes(cfg.maxFileBytes),
        }),
      );
      continue;
    }
    if (total + file.size > cfg.maxTotalBytes) {
      // A later, smaller file may still fit the remaining budget, so skip this
      // one rather than abandoning the rest of the selection. De-dup the notice
      // so several oversized files don't stack identical messages.
      const err = t("chat.attachmentTotalTooLarge", {
        max: formatBytes(cfg.maxTotalBytes),
      });
      if (!errors.includes(err)) {
        errors.push(err);
      }
      continue;
    }

    let dataUrl;
    try {
      dataUrl = await readAsDataUrl(file);
    } catch {
      errors.push(t("chat.attachmentReadFailed", { name: file.name || t("common.file") }));
      continue;
    }
    const { mime, base64 } = splitDataUrl(dataUrl, file.type);
    const mimeType = mime || "application/octet-stream";
    const kind = attachmentKindFromMime(mimeType);
    staged.push({
      id: `staged-${stagedSeq++}`,
      filename: file.name || t("common.attachment"),
      mimeType,
      kind,
      sizeBytes: file.size,
      sizeLabel: formatBytes(file.size),
      dataBase64: base64,
      // Only images carry a preview URL; it is the full data URL so the
      // composer can render a thumbnail without a byte-fetch round trip.
      previewUrl: kind === "image" ? dataUrl : null,
    });
    count += 1;
    total += file.size;
  }

  return { staged, errors };
}
