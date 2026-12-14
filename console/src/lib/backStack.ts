/**
 * Unified LIFO back-navigation stack for overlays (Lightbox, CallOverlay,
 * Sheets). Each mounted modal surface registers a handler that returns `true`
 * when it consumes a back action (e.g., Android hardware/gesture Back).
 */
type BackHandler = () => boolean

const stack: BackHandler[] = []

export function registerBackHandler(handler: BackHandler): () => void {
  stack.push(handler)
  return () => {
    const idx = stack.lastIndexOf(handler)
    if (idx !== -1) stack.splice(idx, 1)
  }
}

/** True when `handler` is the topmost open modal surface in LIFO open order. */
export function isTopBackHandler(handler: BackHandler): boolean {
  return stack.length > 0 && stack[stack.length - 1] === handler
}

/** Invoke handlers from topmost to bottommost until one consumes the back action. */
export function dispatchBack(): boolean {
  for (let i = stack.length - 1; i >= 0; i -= 1) {
    if (stack[i]()) return true
  }
  return false
}
