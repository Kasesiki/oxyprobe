export function startVisiblePolling(
  callback: () => void,
  intervalMs: number
): () => void {
  const timer = window.setInterval(() => {
    if (document.visibilityState === "visible") callback()
  }, intervalMs)
  const onVisibility = () => {
    if (document.visibilityState === "visible") callback()
  }
  document.addEventListener("visibilitychange", onVisibility)
  return () => {
    window.clearInterval(timer)
    document.removeEventListener("visibilitychange", onVisibility)
  }
}
