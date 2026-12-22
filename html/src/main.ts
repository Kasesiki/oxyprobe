import "./index.css"

import { initHeader } from "@/components/header"
import { byId, setHidden } from "@/lib/dom"
import { initTheme } from "@/lib/theme"
import { bindDialogDismiss } from "@/lib/ui"
import { mountAdmin } from "@/pages/admin"
import { mountOverview } from "@/pages/overview"

initTheme()

const adminRoute =
  window.location.pathname === "/admin" || window.location.pathname.startsWith("/admin/")
initHeader(adminRoute ? "admin" : "overview")
setHidden(byId("overview-page"), adminRoute)
setHidden(byId("admin-page"), !adminRoute)

for (const dialog of Array.from(document.querySelectorAll<HTMLDialogElement>("dialog.modal"))) {
  bindDialogDismiss(dialog)
}

if (adminRoute) {
  mountAdmin()
} else {
  mountOverview()
}
