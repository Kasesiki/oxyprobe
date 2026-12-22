import { byId, setHidden } from "@/lib/dom"

/** Reveal the static header actions that belong to the current page. */
export function initHeader(active: "overview" | "admin"): void {
  const overviewNav = byId<HTMLAnchorElement>("nav-overview")
  const adminNav = byId<HTMLAnchorElement>("nav-admin")
  overviewNav.classList.toggle("btn-secondary", active === "overview")
  overviewNav.classList.toggle("btn-ghost", active !== "overview")
  adminNav.classList.toggle("btn-secondary", active === "admin")
  adminNav.classList.toggle("btn-ghost", active !== "admin")
  if (active === "overview") {
    overviewNav.setAttribute("aria-current", "page")
    adminNav.removeAttribute("aria-current")
  } else {
    adminNav.setAttribute("aria-current", "page")
    overviewNav.removeAttribute("aria-current")
  }
  setHidden(byId("overview-refresh"), active !== "overview")
  byId("overview-auto-badge").hidden = active !== "overview"
}

export function setAdminHeaderActions(visible: boolean): void {
  setHidden(byId("admin-refresh"), !visible)
  setHidden(byId("admin-logout"), !visible)
}
