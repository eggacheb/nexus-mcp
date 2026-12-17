import type {
  TauriResizeDirection,
  TauriWindowChromeController,
} from "../../lib/tauriDesktop";

export interface DesktopResizeHandlesProps {
  chrome: TauriWindowChromeController;
}

const RESIZE_HANDLES: ReadonlyArray<{
  dir: TauriResizeDirection;
  mod: string;
}> = [
  { dir: "North", mod: "n" },
  { dir: "South", mod: "s" },
  { dir: "East", mod: "e" },
  { dir: "West", mod: "w" },
  { dir: "NorthWest", mod: "nw" },
  { dir: "NorthEast", mod: "ne" },
  { dir: "SouthWest", mod: "sw" },
  { dir: "SouthEast", mod: "se" },
];

export function DesktopResizeHandles({ chrome }: DesktopResizeHandlesProps) {
  if (chrome.platform === "macos" || chrome.maximized) {
    return null;
  }

  return (
    <>
      {RESIZE_HANDLES.map((item) => (
        <div
          key={item.dir}
          className={"dt-resize-handle dt-resize-handle--" + item.mod}
          data-resize-dir={item.dir}
          data-no-drag
          aria-hidden="true"
          onMouseDown={(e) => {
            if (e.button !== 0) return;
            e.preventDefault();
            e.stopPropagation();
            chrome.startResize(item.dir);
          }}
        />
      ))}
    </>
  );
}
