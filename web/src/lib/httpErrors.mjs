export const FOLDER_PICKER_BUSY_PREFIX = "DESKTOP_FOLDER_PICKER_BUSY:";

export class HttpStatusError extends Error {
  constructor(message, status) {
    super(message);
    this.name = "HttpStatusError";
    this.status = status;
  }
}

export function parseStatusAndTextCore(status, ok, text) {
  let data = null;
  let parsedOk = false;
  if (text) {
    try {
      data = JSON.parse(text);
      parsedOk = true;
    } catch {
      data = { error: text };
    }
  } else if (status === 204) {
    data = {};
    parsedOk = true;
  }

  if (!ok) {
    const errMsg =
      typeof data === "object" &&
      data !== null &&
      "error" in data &&
      typeof data.error === "string"
        ? data.error
        : "请求失败 (HTTP " + String(status) + ")";
    throw new HttpStatusError(errMsg, status);
  }

  if (!parsedOk || typeof data !== "object" || data === null || Array.isArray(data)) {
    throw new HttpStatusError(
      "服务返回了非预期的响应格式 (HTTP " + String(status) + ")",
      status
    );
  }

  return data;
}

export function isFolderPickerBusyErrorCore(err) {
  if (err && typeof err === "object") {
    if ("status" in err && err.status === 429) {
      return true;
    }
    if ("name" in err && err.name === "DesktopFolderPickerBusyError") {
      return true;
    }
  }
  const msg = err instanceof Error ? err.message : String(err || "");
  return msg.includes(FOLDER_PICKER_BUSY_PREFIX);
}
