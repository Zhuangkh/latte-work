const BASE64_CHUNK = 0x8000;

export function encodeWireBase64(bytes: Uint8Array): string {
  if (bytes.length === 0) return "";
  const parts: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += BASE64_CHUNK) {
    const slice = bytes.subarray(offset, offset + BASE64_CHUNK);
    parts.push(String.fromCharCode(...slice));
  }
  return btoa(parts.join(""));
}

export function decodeWireBytes(
  data: readonly number[],
  dataBase64?: string | null,
): Uint8Array {
  if (typeof dataBase64 === "string" && dataBase64.length > 0) {
    let binary: string;
    try {
      binary = atob(dataBase64);
    } catch {
      throw new Error("二进制数据 Base64 解码失败");
    }
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) {
      out[i] = binary.charCodeAt(i);
    }
    return out;
  }
  for (let i = 0; i < data.length; i++) {
    const byte = data[i];
    if (!Number.isInteger(byte) || byte < 0 || byte > 255) {
      throw new Error("二进制字节数组包含无效数值");
    }
  }
  return Uint8Array.from(data);
}
