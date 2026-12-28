import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
// Matches the .sr-side slide-out (0.7s) so the panel unmounts once it is off screen.
const CLOSE_MS = 700;

// Phones get a bottom sheet. The .sr-side look is unlayered, so these overrides are !important.
const SHEET = "max-sm:top-auto! max-sm:w-full! max-sm:max-h-[88dvh]! max-sm:rounded-t-[28px] max-sm:border-t max-sm:border-line";

// A dialog that slides in from the inline end (the shared .sr-side and .sr-scrim look),
// and up from the bottom on phones. It stays mounted while it slides out. Escape and the
// scrim call onClose unless `locked`; focus moves in on open, is trapped, and returns to
// the element that opened it.
const SidePanel = ({ open, onClose, labelledBy, locked = false, initialFocusRef, scrimTestId, className = "", children }) => {
  const [mounted, setMounted] = useState(open);
  const [shown, setShown] = useState(false);
  const panelRef = useRef(null);
  const triggerRef = useRef(null);
  const onCloseRef = useRef(onClose);
  const lockedRef = useRef(locked);
  onCloseRef.current = onClose;
  lockedRef.current = locked;

  useEffect(() => {
    if (open) {
      setMounted(true);
      return undefined;
    }
    setShown(false);
    const timer = setTimeout(() => setMounted(false), CLOSE_MS);
    return () => clearTimeout(timer);
  }, [open]);

  // Reading layout commits the closed position first, so adding .is-open slides it in.
  useLayoutEffect(() => {
    if (!open || !mounted || shown || !panelRef.current) return;
    triggerRef.current = document.activeElement;
    void panelRef.current.offsetWidth;
    setShown(true);
  }, [open, mounted, shown]);

  useEffect(() => {
    if (!shown) return undefined;
    const panel = panelRef.current;
    const root = document.documentElement;
    root.classList.add("sr-locked");
    const target = initialFocusRef?.current || panel?.querySelector(FOCUSABLE) || panel;
    target?.focus({ preventScroll: true });

    const onKeyDown = (event) => {
      if (event.key === "Escape") {
        if (lockedRef.current) return;
        event.preventDefault();
        onCloseRef.current();
        return;
      }
      if (event.key !== "Tab" || !panel) return;
      const items = Array.from(panel.querySelectorAll(FOCUSABLE)).filter((el) => el.offsetWidth || el.offsetHeight);
      if (items.length === 0) {
        event.preventDefault();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      if (event.shiftKey && (document.activeElement === first || document.activeElement === panel)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);

    return () => {
      document.removeEventListener("keydown", onKeyDown);
      root.classList.remove("sr-locked");
      const trigger = triggerRef.current;
      if (trigger && trigger.isConnected && typeof trigger.focus === "function") trigger.focus({ preventScroll: true });
    };
  }, [shown, initialFocusRef]);

  if (!mounted) return null;

  return createPortal(
    <>
      <div
        className={`sr-scrim${shown ? " is-open" : ""}`}
        aria-hidden="true"
        data-testid={scrimTestId}
        onClick={() => {
          if (!lockedRef.current) onCloseRef.current();
        }}
      />
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={labelledBy}
        aria-hidden={shown ? undefined : "true"}
        inert={shown ? undefined : true}
        tabIndex={-1}
        className={`sr-side ${SHEET} ${shown ? "is-open max-sm:[transform:none]!" : "max-sm:[transform:translateY(105%)]!"} ${className}`}
      >
        {children}
      </div>
    </>,
    document.body
  );
};

export default SidePanel;
