import { invoke } from "@tauri-apps/api/core";

function isNativeTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

const WINDOW_MS = 10_000;
const MAX_REPORTS_PER_WINDOW = 20;

let windowStart = 0;
let windowCount = 0;
let recentSignature = "";
let recentAt = 0;

function allowReport(signature: string, now: number): boolean {
  if (signature === recentSignature && now - recentAt < 2_000) {
    return false;
  }
  recentSignature = signature;
  recentAt = now;
  if (now - windowStart >= WINDOW_MS) {
    windowStart = now;
    windowCount = 1;
    return true;
  }
  if (windowCount >= MAX_REPORTS_PER_WINDOW) {
    return false;
  }
  windowCount += 1;
  return true;
}

export function formatUnknownError(reason: unknown): {
  message: string;
  stack?: string;
} {
  if (reason instanceof Error) {
    return {
      message: reason.message || reason.name || "Unhandled Error",
      stack: reason.stack,
    };
  }
  if (typeof reason === "string") {
    return { message: reason };
  }
  try {
    return { message: JSON.stringify(reason) };
  } catch {
    return { message: String(reason) };
  }
}

export function reportFrontendError(
  source: string,
  message: string,
  stack?: string,
  level: "error" | "warn" = "error",
): void {
  const trimmed = message.trim() || "Unknown frontend error";
  const signature = `${source}:${trimmed.slice(0, 200)}`;
  if (!allowReport(signature, Date.now())) {
    return;
  }
  if (!isNativeTauri()) {
    return;
  }
  void invoke("log_frontend_error", {
    level,
    source: source.slice(0, 128),
    message: trimmed.slice(0, 2048),
    stack: stack ? stack.slice(0, 4096) : null,
  }).catch(() => undefined);
}

let installed = false;

export function installGlobalErrorReporting(): () => void {
  if (installed || typeof window === "undefined") {
    return () => undefined;
  }
  installed = true;
  const onError = (event: ErrorEvent) => {
    const detail = event.error
      ? formatUnknownError(event.error)
      : {
          message: event.message || "Uncaught window error",
          stack: event.filename
            ? `${event.filename}:${event.lineno}:${event.colno}`
            : undefined,
        };
    reportFrontendError("window.error", detail.message, detail.stack);
  };
  const onRejection = (event: PromiseRejectionEvent) => {
    const detail = formatUnknownError(event.reason);
    reportFrontendError(
      "window.unhandledrejection",
      detail.message,
      detail.stack,
    );
  };
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);
  return () => {
    window.removeEventListener("error", onError);
    window.removeEventListener("unhandledrejection", onRejection);
    installed = false;
  };
}

export function resetErrorReportingForTests(): void {
  windowStart = 0;
  windowCount = 0;
  recentSignature = "";
  recentAt = 0;
}
