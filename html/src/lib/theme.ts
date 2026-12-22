import { byId } from "./dom"

const STORAGE_KEY = "oxyprobe-theme"
type Theme = "light" | "dark"

function systemTheme(): Theme {
  return window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light"
}

function storedTheme(): Theme | null {
  try {
    const value = window.localStorage.getItem(STORAGE_KEY)
    return value === "light" || value === "dark" ? value : null
  } catch {
    return null
  }
}

function apply(theme: Theme): void {
  document.documentElement.classList.toggle("dark", theme === "dark")
}

export function initTheme(): void {
  apply(storedTheme() ?? systemTheme())
  window
    .matchMedia("(prefers-color-scheme: dark)")
    .addEventListener("change", (event) => {
      if (!storedTheme()) apply(event.matches ? "dark" : "light")
    })
  byId("theme-toggle").addEventListener("click", toggleTheme)
}

export function toggleTheme(): void {
  const next: Theme = document.documentElement.classList.contains("dark")
    ? "light"
    : "dark"
  apply(next)
  try {
    window.localStorage.setItem(STORAGE_KEY, next)
  } catch {
    // Ignore storage failures (private mode); the theme still changes.
  }
}
