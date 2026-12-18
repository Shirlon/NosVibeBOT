import { describe, expect, it } from 'vitest'
import { type RowBounds, moved, targetIndexForY } from './sortable.ts'

describe('moved', () => {
  it('moves an item forward and backward without mutating the input', () => {
    const items = ['a', 'b', 'c', 'd']
    expect(moved(items, 0, 2)).toEqual(['b', 'c', 'a', 'd'])
    expect(moved(items, 3, 1)).toEqual(['a', 'd', 'b', 'c'])
    expect(items).toEqual(['a', 'b', 'c', 'd'])
  })

  it('returns a shallow copy when indices are equal or out of range', () => {
    const items = ['a', 'b']
    expect(moved(items, 1, 1)).toEqual(['a', 'b'])
    expect(moved(items, -1, 0)).toEqual(['a', 'b'])
    expect(moved(items, 0, 5)).toEqual(['a', 'b'])
  })
})

describe('targetIndexForY', () => {
  it('reorders across uniform rows using midpoints', () => {
    const rows: RowBounds[] = [
      { top: 0, bottom: 40 },
      { top: 46, bottom: 86 },
      { top: 92, bottom: 132 },
    ]
    // Dragging first row down past row 1 midpoint (66) and row 2 midpoint (112).
    expect(targetIndexForY(rows, 0, 60)).toBe(0)
    expect(targetIndexForY(rows, 0, 67)).toBe(1)
    expect(targetIndexForY(rows, 0, 120)).toBe(2)

    // Dragging last row up past row 1 midpoint (66) and row 0 midpoint (20).
    expect(targetIndexForY(rows, 2, 70)).toBe(2)
    expect(targetIndexForY(rows, 2, 65)).toBe(1)
    expect(targetIndexForY(rows, 2, 10)).toBe(0)
  })

  it('does not oscillate after swapping rows of different heights', () => {
    // Tall dragged row (height 120) above short row (height 40):
    const beforeDown: RowBounds[] = [
      { top: 0, bottom: 120 },
      { top: 126, bottom: 166 },
    ]
    const pointerY = 150 // past short row midpoint (146)
    expect(targetIndexForY(beforeDown, 0, pointerY)).toBe(1)

    // After swap: short row is now at top (0..40, midpoint 20), tall row is at 46..166.
    const afterDown: RowBounds[] = [
      { top: 0, bottom: 40 },
      { top: 46, bottom: 166 },
    ]
    // Same pointer position stays at index 1 (no flip-flop back to 0).
    expect(targetIndexForY(afterDown, 1, pointerY)).toBe(1)
  })
})
