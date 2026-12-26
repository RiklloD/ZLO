// Loaded only when the destination thread exists and a file needs to be sent.
import {
  ApiError,
  apiFetch,
  ATTACHMENT_CHUNK_BYTES,
  type ApiRecord,
  type PendingFile,
  type ProductInboundAttachment,
} from "./api";

async function chunkDigest(bytes: ArrayBuffer): Promise<string> {
  // Tailnet HTTP origins can lack SubtleCrypto. Load the JS implementation
  // only there, keeping the ordinary secure-origin path native.
  const digest = globalThis.crypto?.subtle
    ? new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))
    : (await import("@noble/hashes/sha256")).sha256(new Uint8Array(bytes));
  return Array.from(digest, b => b.toString(16).padStart(2, "0")).join("");
}

export async function uploadFile(
  route: string,
  { filename, mime_type, transfer: { file, id } }: PendingFile,
  checkSession: () => void,
): Promise<ProductInboundAttachment> {
  const prefix = `${route}/${encodeURIComponent(id)}`;
  let offset = 0;
  do {
    const body = await file.slice(offset, offset + ATTACHMENT_CHUNK_BYTES).arrayBuffer();
    if (!body.byteLength && offset < file.size) throw new Error("Could not read the file");
    const digest = await chunkDigest(body);
    for (let attempt = 0; ; attempt++) {
      checkSession();
      let receipt: ApiRecord;
      try {
        receipt = await apiFetch(`${prefix}/${offset}/${file.size}`, {
          method: "POST",
          headers: { "Content-Type": "application/octet-stream", "X-ZLO-SHA256": digest },
          body,
          signal: AbortSignal.timeout(120_000),
        });
      } catch (error) {
        const status = error instanceof ApiError ? error.status : undefined;
        const transient = status === 429 || (status != null && status >= 500) || error instanceof TypeError ||
          (error instanceof DOMException && error.name === "TimeoutError");
        if (!transient || attempt >= 3) throw error;
        const seconds = error instanceof ApiError ? Number(error.headers?.get("retry-after")) : 0;
        await new Promise(resolve => setTimeout(resolve, Math.min(60_000, seconds * 1000 || 500 * 2 ** attempt)));
        continue;
      }
      const next = receipt?.next;
      if (typeof next !== "number" || !Number.isSafeInteger(next) ||
          next < offset + body.byteLength || next > file.size ||
          (next !== file.size && next % ATTACHMENT_CHUNK_BYTES !== 0)) {
        throw new Error("Invalid file upload offset");
      }
      offset = next;
      break;
    }
  } while (offset < file.size);
  return { filename, mime_type, data_base64: "", path: `zlo-upload:${id}:${file.size}` };
}
