export type ToastTone = "ok" | "error" | "info";

export interface ToastItem {
  id: number;
  message: string;
  tone: ToastTone;
}

const DEFAULT_DURATION_MS: Record<ToastTone, number> = {
  ok: 3_500,
  info: 3_500,
  error: 6_500,
};

let nextId = 1;
let items = $state<ToastItem[]>([]);
const timers = new Map<number, ReturnType<typeof setTimeout>>();

export function getToasts(): ToastItem[] {
  return items;
}

export function dismissToast(id: number): void {
  const timer = timers.get(id);
  if (timer) {
    clearTimeout(timer);
    timers.delete(id);
  }
  items = items.filter((item) => item.id !== id);
}

export function pushToast(
  message: string,
  tone: ToastTone = "ok",
  durationMs = DEFAULT_DURATION_MS[tone],
): number {
  const text = message.trim();
  if (!text) return 0;

  // Deduplicate identical live toast to avoid stacking spam on repeated clicks.
  const existing = items.find((t) => t.message === text && t.tone === tone);
  if (existing) {
    const oldTimer = timers.get(existing.id);
    if (oldTimer) clearTimeout(oldTimer);
    if (durationMs > 0) {
      timers.set(
        existing.id,
        setTimeout(() => dismissToast(existing.id), durationMs),
      );
    }
    return existing.id;
  }

  const id = nextId++;
  items = [...items.slice(-4), { id, message: text, tone }];
  if (durationMs > 0) {
    timers.set(
      id,
      setTimeout(() => dismissToast(id), durationMs),
    );
  }
  return id;
}

export function toast(message: string, tone: ToastTone = "ok"): number {
  return pushToast(message, tone);
}

export function toastError(message: string): number {
  return pushToast(message, "error");
}
