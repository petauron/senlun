import type { InjectionKey, Ref } from 'vue'

export const dataTooltipGroupKey: InjectionKey<Ref<string | null>> = Symbol('data-tooltip-group')
