import { type KeyboardEvent, type PointerEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { moved, targetIndexForY } from './sortable.ts'

interface Props<T> {
  items: T[]
  /** What tells an item apart from the others; stable while it is dragged. */
  keyOf: (item: T) => string | number
  /** Called with the items in their new order once one was dropped somewhere else. */
  onReorder: (items: T[]) => void
  children: (item: T, index: number) => ReactNode
  className?: string
  'aria-label'?: string
}

interface ActiveDrag {
  pointerId: number
  from: number
  over: number
}

/**
 * A list whose rows are put in order by dragging them by their handle (or with the arrow
 * keys while focused on the handle). Uses pointer events rather than HTML5 drag-and-drop so
 * reordering works reliably inside an elevated WebView2 window.
 */
export function SortableList<T>({ items, keyOf, onReorder, children, className, ...rest }: Props<T>) {
  const [drag, setDrag] = useState<{ from: number; over: number }>()
  const listRef = useRef<HTMLOListElement>(null)
  const dragRef = useRef<ActiveDrag | null>(null)
  const latestRef = useRef({ items, onReorder })
  useEffect(() => {
    latestRef.current = { items, onReorder }
  })

  const isDragging = drag !== undefined

  useEffect(() => {
    if (!isDragging) return

    const finish = (commit: boolean) => {
      const active = dragRef.current
      if (!active) return
      dragRef.current = null
      const list = listRef.current
      if (list) {
        try {
          if (list.hasPointerCapture(active.pointerId)) list.releasePointerCapture(active.pointerId)
        } catch {
          // Ignore if capture was already released.
        }
      }
      setDrag(undefined)
      if (commit && active.from !== active.over) {
        const { items: current, onReorder: reorder } = latestRef.current
        reorder(moved(current, active.from, active.over))
      }
    }

    const onPointerMove = (e: globalThis.PointerEvent) => {
      const active = dragRef.current
      if (!active || e.pointerId !== active.pointerId) return
      const list = listRef.current
      if (!list) return
      const rows = Array.from(list.children, (el) => el.getBoundingClientRect())
      const nextOver = targetIndexForY(rows, active.over, e.clientY)
      if (nextOver !== active.over) {
        active.over = nextOver
        setDrag({ from: active.from, over: nextOver })
      }
    }

    const onPointerUp = (e: globalThis.PointerEvent) => {
      if (dragRef.current?.pointerId === e.pointerId) finish(true)
    }

    const onPointerCancel = (e: globalThis.PointerEvent) => {
      if (dragRef.current?.pointerId === e.pointerId) finish(false)
    }

    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') finish(false)
    }

    window.addEventListener('pointermove', onPointerMove)
    window.addEventListener('pointerup', onPointerUp)
    window.addEventListener('pointercancel', onPointerCancel)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('pointermove', onPointerMove)
      window.removeEventListener('pointerup', onPointerUp)
      window.removeEventListener('pointercancel', onPointerCancel)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [isDragging])

  const startDrag = (index: number) => (e: PointerEvent<HTMLSpanElement>) => {
    if (e.button !== 0 || items.length < 2) return
    e.preventDefault()
    e.stopPropagation()
    const list = listRef.current
    if (list) {
      try {
        list.setPointerCapture(e.pointerId)
      } catch {
        // Synthetic or unsupported pointer capture: window listeners still handle the drag.
      }
    }
    dragRef.current = { pointerId: e.pointerId, from: index, over: index }
    setDrag({ from: index, over: index })
  }

  const onHandleKeyDown = (index: number) => (e: KeyboardEvent<HTMLSpanElement>) => {
    if (e.key === 'ArrowUp' && index > 0) {
      e.preventDefault()
      onReorder(moved(items, index, index - 1))
    } else if (e.key === 'ArrowDown' && index < items.length - 1) {
      e.preventDefault()
      onReorder(moved(items, index, index + 1))
    }
  }

  const shown = drag ? moved(items, drag.from, drag.over) : items

  return (
    <ol ref={listRef} className={`sortable ${className ?? ''}`} data-dragging={isDragging || undefined} {...rest}>
      {shown.map((item, index) => (
        <li key={keyOf(item)} data-dragged={(drag && index === drag.over) || undefined}>
          <span
            className="grip"
            role="button"
            tabIndex={0}
            aria-label="Drag to reorder"
            title="Drag or use arrow keys to reorder"
            onPointerDown={startDrag(index)}
            onKeyDown={onHandleKeyDown(index)}
          />
          {children(item, index)}
        </li>
      ))}
    </ol>
  )
}
