import { ElMessage } from "element-plus";

type Kind = "success" | "warning" | "error" | "info";

let host: HTMLElement | null = null;

function toastHost(): HTMLElement {
  if (!host) {
    host = document.createElement("div");
    host.className = "cc-toast-host";
    document.body.appendChild(host);
  }
  return host;
}

function show(kind: Kind, message: string) {
  ElMessage({ message, type: kind, appendTo: toastHost(), offset: 0 });
}

/**
 * Wizard-wide feedback. Toasts live in a bottom-right stack so they never cover the
 * step header (the step context is exactly what a user needs while a command runs).
 */
export const notify = {
  success: (message: string) => show("success", message),
  warning: (message: string) => show("warning", message),
  error: (message: string) => show("error", message),
  info: (message: string) => show("info", message),
};
