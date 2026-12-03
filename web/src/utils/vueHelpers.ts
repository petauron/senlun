import type { Ref } from 'vue'
import { getCurrentScope, onScopeDispose, ref, watch } from 'vue'

export function reactiveOmit<T extends object, K extends keyof T>(obj: T, ...keys: K[]): Omit<T, K> {
  const omitted = new Set<PropertyKey>([...keys, '__v_raw'])
  return new Proxy({} as Omit<T, K>, {
    get(_, key) {
      return omitted.has(key)
        ? undefined
        : Reflect.get(obj, key)
    },
    has(_, key) {
      return !omitted.has(key) && Reflect.has(obj, key)
    },
    ownKeys() {
      return Reflect.ownKeys(obj).filter(key => !omitted.has(key))
    },
    getOwnPropertyDescriptor(_, key) {
      if (omitted.has(key))
        return undefined
      const desc = Reflect.getOwnPropertyDescriptor(obj, key)
      return desc
        ? { ...desc, configurable: true }
        : undefined
    },
  })
}

export function useIntervalFn(
  cb: () => void,
  interval: number,
  options: { immediate?: boolean } = {},
) {
  let timer: ReturnType<typeof setInterval> | null = null
  const pause = () => {
    if (timer !== null) {
      clearInterval(timer)
      timer = null
    }
  }
  const resume = () => {
    pause()
    timer = setInterval(cb, interval)
  }
  if (options.immediate !== false)
    resume()
  if (getCurrentScope())
    onScopeDispose(pause)
  return { pause, resume }
}

export function useNow(options: { interval?: number } = {}): Ref<Date> {
  const now = ref(new Date())
  useIntervalFn(() => {
    now.value = new Date()
  }, options.interval ?? 1000)
  return now
}

export function useMediaQuery(query: string): Ref<boolean> {
  const matches = ref(false)
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    const mql = window.matchMedia(query)
    matches.value = mql.matches
    const update = (event: MediaQueryListEvent) => {
      matches.value = event.matches
    }
    mql.addEventListener('change', update)
    if (getCurrentScope())
      onScopeDispose(() => mql.removeEventListener('change', update))
  }
  return matches
}

export function usePreferredDark(): Ref<boolean> {
  return useMediaQuery('(prefers-color-scheme: dark)')
}

export function useDocumentVisibility(): Ref<DocumentVisibilityState> {
  const state = ref<DocumentVisibilityState>(
    typeof document !== 'undefined'
      ? document.visibilityState
      : 'visible',
  )
  if (typeof document !== 'undefined') {
    const update = () => {
      state.value = document.visibilityState
    }
    document.addEventListener('visibilitychange', update)
    if (getCurrentScope())
      onScopeDispose(() => document.removeEventListener('visibilitychange', update))
  }
  return state
}

export function useDebounceFn<T extends (...args: any[]) => void>(
  fn: T,
  delay: number,
): (...args: Parameters<T>) => void {
  let timer: ReturnType<typeof setTimeout> | null = null
  const cancel = () => {
    if (timer !== null) {
      clearTimeout(timer)
      timer = null
    }
  }
  if (getCurrentScope())
    onScopeDispose(cancel)
  return (...args: Parameters<T>) => {
    cancel()
    timer = setTimeout(() => {
      timer = null
      fn(...args)
    }, delay)
  }
}

export function useLocalStorage<T>(key: string, initialValue: T): Ref<T> {
  const isJson = initialValue !== null && typeof initialValue === 'object'
  const read = (): T => {
    try {
      const raw = localStorage.getItem(key)
      if (raw === null)
        return initialValue
      return isJson
        ? JSON.parse(raw) as T
        : raw as T
    }
    catch {
      return initialValue
    }
  }
  const state = ref(read()) as Ref<T>
  watch(state, (value) => {
    try {
      if (value == null) {
        localStorage.removeItem(key)
      }
      else {
        localStorage.setItem(
          key,
          isJson
            ? JSON.stringify(value)
            : String(value),
        )
      }
    }
    catch { /* Storage may be disabled in private browsing. */ }
  }, { flush: 'sync', deep: isJson })
  return state
}
