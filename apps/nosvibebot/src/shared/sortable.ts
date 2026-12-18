/** `items` with the one at `from` moved to `to`. */
export function moved<T>(items: readonly T[], from: number, to: number): T[] {
  const next = [...items]
  if (from < 0 || from >= next.length || to < 0 || to >= next.length || from === to) return next
  next.splice(to, 0, ...next.splice(from, 1))
  return next
}

export interface RowBounds {
  top: number
  bottom: number
}

/**
 * Given the current vertical bounds of every row in the rendered list and the
 * index of the row being dragged, returns the new index for pointer position `clientY`.
 *
 * Uses each neighboring row's vertical midpoint as its swap threshold, which stays
 * oscillation-free even when rows have different heights.
 */
export function targetIndexForY(rows: readonly RowBounds[], currentOver: number, clientY: number): number {
  if (rows.length <= 1) return 0
  const clamped = Math.max(0, Math.min(rows.length - 1, currentOver))

  for (let i = 0; i < clamped; i++) {
    const row = rows[i]
    if (row && clientY < (row.top + row.bottom) / 2) return i
  }

  for (let i = rows.length - 1; i > clamped; i--) {
    const row = rows[i]
    if (row && clientY > (row.top + row.bottom) / 2) return i
  }

  return clamped
}
