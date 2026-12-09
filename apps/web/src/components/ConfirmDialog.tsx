import { useEffect, useRef } from "react";

interface ConfirmDialogProps {
  open: boolean;
  title: string;
  description: string;
  confirmLabel?: string;
  destructive?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}

export function ConfirmDialog({
  open,
  title,
  description,
  confirmLabel = "Confirm",
  destructive = false,
  onConfirm,
  onCancel,
}: ConfirmDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      dialog.showModal();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  }, [open]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const handleClose = () => {
      const value = dialog.returnValue;
      dialog.returnValue = "";
      if (value === "confirm") {
        onConfirm();
      } else {
        onCancel();
      }
    };
    dialog.addEventListener("close", handleClose);
    return () => dialog.removeEventListener("close", handleClose);
  }, [onConfirm, onCancel]);

  return (
    <dialog ref={dialogRef} className="modal-dialog" aria-labelledby="confirm-dialog-title">
      <h1 id="confirm-dialog-title" style={{ fontSize: "16px", marginBottom: "8px" }}>
        {title}
      </h1>
      <p className="muted" style={{ fontSize: "13px" }}>
        {description}
      </p>
      <form method="dialog" className="dialog-actions">
        <button type="submit" value="cancel" className="btn" autoFocus>
          Cancel
        </button>
        <button
          type="submit"
          value="confirm"
          className={destructive ? "btn btn-danger" : "btn btn-primary"}
        >
          {confirmLabel}
        </button>
      </form>
    </dialog>
  );
}
