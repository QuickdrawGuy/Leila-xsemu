import { X } from "lucide-react";
import { createContext, useContext, useEffect, useId, useRef } from "react";
import { createPortal } from "react-dom";

export const Problem = createContext({ text: "", close: () => {} });

export function Dialog({ title, children, onClose, dismissOnBackdrop = true }: { dismissOnBackdrop?: boolean; title: string; children: React.ReactNode; onClose: () => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const problem = useContext(Problem);
  useEffect(() => {
    const el = ref.current;
    const before = document.activeElement as HTMLElement;
    el?.showModal();
    return () => {
      el?.close();
      before?.focus();
    };
  }, []);
  return createPortal(
    <dialog
      aria-labelledby={titleId}
      ref={ref}
      className="cas-dialog"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (dismissOnBackdrop && e.target === e.currentTarget) {
          const r = e.currentTarget.getBoundingClientRect();
          if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) onClose();
        }
      }}
    >
      <header>
        <h2 id={titleId}>{title}</h2>
        <button className="icon-button" aria-label="Close dialog" onClick={onClose}>
          <X size={17} />
        </button>
      </header>
      {problem.text && (
        <div role="alert" className="notice-problem flex items-center justify-between gap-3 border-b px-6 py-2 text-[12px]">
          <span>{problem.text}</span>
          <button className="icon-button" aria-label="Close message" onClick={problem.close}><X size={15} /></button>
        </div>
      )}
      {children}
    </dialog>,
    document.body,
  );
}
