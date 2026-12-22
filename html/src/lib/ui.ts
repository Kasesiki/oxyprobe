import { byId, query, setHidden, setText } from "./dom"

const TOAST_MS = 2_800

export function toast(message: string, isError = false): void {
  const region = byId<HTMLElement>("toast-region")
  const item = document.createElement("div")
  item.className = isError ? "toast toast-error" : "toast"
  item.textContent = message
  region.appendChild(item)
  window.setTimeout(() => item.remove(), TOAST_MS)
}

export function bindDialogDismiss(dialog: HTMLDialogElement): void {
  dialog.addEventListener("click", (event) => {
    if (event.target === dialog) dialog.close()
  })
}

export function confirmDialog(options: {
  title: string
  description: string
  confirmLabel?: string
}): Promise<boolean> {
  const dialog = byId<HTMLDialogElement>("confirm-dialog")
  setText(byId("confirm-title"), options.title)
  setText(byId("confirm-description"), options.description)
  setText(byId("confirm-ok"), options.confirmLabel ?? "确认")
  return new Promise((resolve) => {
    let confirmed = false
    const okButton = byId<HTMLButtonElement>("confirm-ok")
    const cancelButton = byId<HTMLButtonElement>("confirm-cancel")
    const finish = () => {
      okButton.removeEventListener("click", onOk)
      cancelButton.removeEventListener("click", onCancel)
      dialog.removeEventListener("close", onClose)
      resolve(confirmed)
    }
    const onOk = () => {
      confirmed = true
      dialog.close()
    }
    const onCancel = () => dialog.close()
    const onClose = () => finish()
    okButton.addEventListener("click", onOk)
    cancelButton.addEventListener("click", onCancel)
    dialog.addEventListener("close", onClose)
    dialog.showModal()
  })
}

export function setAlert(node: HTMLElement, message: string | null): void {
  setText(node, message ?? "")
  setHidden(node, !message)
}
