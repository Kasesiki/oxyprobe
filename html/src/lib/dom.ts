/** Small DOM helpers for binding the static HTML skeleton in index.html. */

export function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id)
  if (!node) throw new Error(`missing element #${id}`)
  return node as T
}

export function query<T extends Element>(root: ParentNode, selector: string): T {
  const node = root.querySelector(selector)
  if (!node) throw new Error(`missing element ${selector}`)
  return node as T
}

export function queryAll<T extends Element>(root: ParentNode, selector: string): T[] {
  return Array.from(root.querySelectorAll<T>(selector))
}

export function setText(node: Element | null | undefined, text: string): void {
  if (node && node.textContent !== text) node.textContent = text
}

export function setHidden(node: HTMLElement | SVGElement | null | undefined, hidden: boolean): void {
  if (!node) return
  if (node.hidden !== hidden) node.hidden = hidden
}

export function cloneTemplate<T extends HTMLElement>(id: string): T {
  const template = byId<HTMLTemplateElement>(id)
  const node = template.content.firstElementChild
  if (!node) throw new Error(`template #${id} is empty`)
  return node.cloneNode(true) as T
}

export function setClass(node: Element, className: string): void {
  if (node.getAttribute("class") !== className) node.setAttribute("class", className)
}
