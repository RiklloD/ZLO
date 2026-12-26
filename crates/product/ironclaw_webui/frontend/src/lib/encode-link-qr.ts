// Connected devices need the encoder only when a pairing QR is shown.
export async function encodeLinkQr(payload: string): Promise<string> {
  const { default: QRCode } = await import("qrcode");
  return QRCode.toDataURL(payload);
}
