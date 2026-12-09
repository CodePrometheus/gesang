import { useEffect, useRef, type ReactNode } from "react";

interface MobileDrawerProps {
  open: boolean;
  onClose: () => void;
  children: ReactNode;
}

export function MobileDrawer({ open, onClose, children }: MobileDrawerProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const scrollerRef = useRef<HTMLDivElement>(null);
  const sheetRef = useRef<HTMLElement>(null);
  const hasBeenVisibleRef = useRef(false);

  useEffect(() => {
    const dialog = dialogRef.current;
    const scroller = scrollerRef.current;
    const sheet = sheetRef.current;
    if (!dialog || !scroller || !sheet) return;

    const visibleThreshold = 1 / Math.max(window.innerWidth, 1);
    const observer = new IntersectionObserver(
      (entries) => {
        const entry = entries.at(-1);
        if (!entry) return;
        if (entry.intersectionRatio >= visibleThreshold) {
          hasBeenVisibleRef.current = true;
        } else if (hasBeenVisibleRef.current && dialog.open) {
          dialog.close();
          onClose();
        }
      },
      { root: dialog, threshold: [visibleThreshold, 1] },
    );
    observer.observe(sheet);

    let removeScrollFallback: (() => void) | undefined;
    if (!CSS.supports("animation-timeline: scroll()")) {
      const onScroll = () => {
        const width = Math.max(sheet.offsetWidth, 1);
        const ratio = Math.max(0, Math.min(1, 1 - scroller.scrollLeft / width));
        dialog.style.setProperty("--drawer-backdrop", String(ratio));
      };
      scroller.addEventListener("scroll", onScroll, { passive: true });
      removeScrollFallback = () => scroller.removeEventListener("scroll", onScroll);
    }

    const onCancel = (event: Event) => {
      if (event.cancelable) {
        event.preventDefault();
        scroller.scrollTo({ left: scroller.offsetWidth, behavior: "auto" });
      }
    };
    dialog.addEventListener("cancel", onCancel);

    return () => {
      observer.disconnect();
      removeScrollFallback?.();
      dialog.removeEventListener("cancel", onCancel);
    };
  }, [onClose]);

  useEffect(() => {
    const dialog = dialogRef.current;
    const scroller = scrollerRef.current;
    if (!dialog || !scroller) return;

    if (open && !dialog.open) {
      hasBeenVisibleRef.current = false;
      dialog.showModal();
      if (!CSS.supports("scroll-initial-target", "nearest")) {
        scroller.scrollTo({ left: scroller.offsetWidth, behavior: "instant" });
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            scroller.scrollTo({ left: 0, behavior: "auto" });
          });
        });
      } else {
        scroller.scrollTo({ left: 0, behavior: "auto" });
      }
    } else if (!open && dialog.open) {
      scroller.scrollTo({ left: scroller.offsetWidth, behavior: "auto" });
    }
  }, [open]);

  return (
    <dialog
      ref={dialogRef}
      id="mobile-nav-drawer"
      className="Drawer"
      aria-label="Navigation drawer"
      onClick={(e) => {
        if (sheetRef.current && !sheetRef.current.contains(e.target as Node)) {
          scrollerRef.current?.scrollTo({
            left: scrollerRef.current.offsetWidth,
            behavior: "auto",
          });
        }
      }}
    >
      <div ref={scrollerRef} className="Drawer-scroller">
        <aside ref={sheetRef} className="Drawer-sheet">
          {children}
        </aside>
      </div>
    </dialog>
  );
}
