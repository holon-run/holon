import { useEffect, useMemo, useRef } from "react";
import { Keyboard, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  SHORTCUT_DEFINITIONS,
  handleDialogTabTrap,
  isApplePlatform,
  isImeComposing,
  type ShortcutCategory,
} from "../../lib/keyboard-shortcuts";

interface ShortcutHelpModalProps {
  open: boolean;
  onClose: () => void;
}

const CATEGORY_ORDER: ShortcutCategory[] = ["switch", "navigation", "layout", "help"];

const CATEGORY_TITLE_KEYS: Record<ShortcutCategory, string> = {
  switch: "shortcuts.categorySwitch",
  navigation: "shortcuts.categoryNavigation",
  layout: "shortcuts.categoryLayout",
  help: "shortcuts.categoryHelp",
};

export function ShortcutHelpModal({ open, onClose }: ShortcutHelpModalProps) {
  const { t } = useTranslation();
  const dialogCardRef = useRef<HTMLDivElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);
  const apple = useMemo(() => isApplePlatform(), []);

  useEffect(() => {
    if (open) {
      if (!wasOpenRef.current) {
        previousFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        closeButtonRef.current?.focus();
      }
      wasOpenRef.current = true;
      return undefined;
    }
    if (wasOpenRef.current) {
      wasOpenRef.current = false;
      const target = previousFocusRef.current;
      previousFocusRef.current = null;
      if (target && target.isConnected) {
        target.focus();
      }
    }
    return undefined;
  }, [open]);

  if (!open) return null;

  return (
    <div
      className="modal-overlay shortcut-help-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("shortcuts.shortcutHelp")}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
      onKeyDown={(event) => {
        if (event.defaultPrevented || isImeComposing(event)) return;
        if (event.key === "Tab") {
          handleDialogTabTrap(event, dialogCardRef.current);
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          onClose();
        }
      }}
    >
      <div className="modal-card shortcut-help-modal" ref={dialogCardRef}>
        <div className="modal-head shortcut-help-head">
          <div className="shortcut-help-title">
            <Keyboard size={17} aria-hidden="true" />
            <div>
              <strong>{t("shortcuts.shortcutHelp")}</strong>
              <p className="shortcut-help-subtitle">{t("shortcuts.shortcutHelpSubtitle")}</p>
            </div>
          </div>
          <button
            ref={closeButtonRef}
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <div className="shortcut-help-body">
          {CATEGORY_ORDER.map((category) => {
            const defs = SHORTCUT_DEFINITIONS.filter((def) => def.category === category);
            if (defs.length === 0) return null;
            return (
              <section className="shortcut-help-group" key={category}>
                <h3>{t(CATEGORY_TITLE_KEYS[category])}</h3>
                <div className="shortcut-help-list">
                  {defs.map((def) => {
                    const keys = apple ? def.macKeys : def.nonMacKeys;
                    return (
                      <div className="shortcut-help-row" key={def.id}>
                        <span>{t(def.labelKey)}</span>
                        <span className="shortcut-help-keys">
                          <span className="shortcut-key-combo">
                            {keys.map((token, idx) => (
                              <kbd key={`${def.id}:${idx}`}>{token}</kbd>
                            ))}
                          </span>
                          {def.secondaryKeys ? (
                            <>
                              <span className="shortcut-key-or">{t("shortcuts.or")}</span>
                              <span className="shortcut-key-combo">
                                {def.secondaryKeys.map((token, idx) => (
                                  <kbd key={`${def.id}:sec:${idx}`}>{token}</kbd>
                                ))}
                              </span>
                            </>
                          ) : null}
                        </span>
                      </div>
                    );
                  })}
                </div>
              </section>
            );
          })}
          <p className="shortcut-help-tip">{t("shortcuts.cheatsheetTip")}</p>
        </div>
      </div>
    </div>
  );
}
