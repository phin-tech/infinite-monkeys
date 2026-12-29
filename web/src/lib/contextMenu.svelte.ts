import type { ContextMenuItem } from "./types";

export interface ContextMenuState {
  open: boolean;
  x: number;
  y: number;
  header: string;
  items: ContextMenuItem[];
}

export const ctxMenu = $state<ContextMenuState>({
  open: false,
  x: 0,
  y: 0,
  header: "",
  items: [],
});

export function openContextMenu(
  event: MouseEvent,
  header: string,
  rawItems: (ContextMenuItem | null | undefined | false)[],
): void {
  event.preventDefault();
  event.stopPropagation();

  // Strip falsy entries and collapse leading, trailing, or consecutive separators.
  const items: ContextMenuItem[] = [];
  for (const item of rawItems) {
    if (!item) continue;
    if (item.sep) {
      if (items.length && !items[items.length - 1].sep) {
        items.push(item);
      }
      continue;
    }
    items.push(item);
  }
  while (items.length && items[items.length - 1].sep) {
    items.pop();
  }
  if (!items.length) {
    closeContextMenu();
    return;
  }

  ctxMenu.header = header;
  ctxMenu.items = items;
  ctxMenu.x = event.clientX;
  ctxMenu.y = event.clientY;
  ctxMenu.open = true;
}

export function closeContextMenu(): void {
  ctxMenu.open = false;
  ctxMenu.header = "";
  ctxMenu.items = [];
}
