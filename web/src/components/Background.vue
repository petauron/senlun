<script setup lang="ts">
import { useId } from 'vue'

withDefaults(defineProps<{ inline?: boolean }>(), {
  inline: false,
})

const patternId = useId()
</script>

<template>
  <div
    :aria-hidden="inline || undefined"
    :class="inline
      ? 'pointer-events-none absolute inset-0 bg-slate-50 dark:bg-slate-900/50'
      : 'background-container'"
  >
    <div
      :class="inline
        ? 'absolute top-0 left-1/2 -ml-152 h-100 w-325 dark:mask-[linear-gradient(white,transparent)]'
        : 'absolute inset-0 mx-0 max-w-none overflow-hidden bg-slate-50 dark:bg-slate-900/50'"
    >
      <div
        :class="inline
          ? 'absolute inset-0 bg-linear-to-r from-emerald-500 to-lime-300 mask-[radial-gradient(farthest-side_at_top,white,transparent)] opacity-40 dark:from-emerald-500/30 dark:to-lime-300/30 dark:opacity-100'
          : 'absolute top-0 left-1/2 -ml-152 h-100 w-325 dark:mask-[linear-gradient(white,transparent)]'"
      >
        <div
          :class="inline
            ? 'contents'
            : 'absolute inset-0 bg-linear-to-r from-emerald-500 to-lime-300 mask-[radial-gradient(farthest-side_at_top,white,transparent)] opacity-40 dark:from-emerald-500/30 dark:to-lime-300/30 dark:opacity-100'"
        >
          <svg
            aria-hidden="true"
            class="absolute inset-x-0 inset-y-[-50%] h-[200%] w-full skew-y-[-18deg] fill-black/40 stroke-black/50 mix-blend-overlay dark:fill-white/2.5 dark:stroke-white/5"
          >
            <defs>
              <pattern :id="patternId" width="72" height="56" patternUnits="userSpaceOnUse" x="-12" y="4">
                <path d="M.5 56V.5H72" fill="none" />
              </pattern>
            </defs>
            <rect width="100%" height="100%" stroke-width="0" :fill="`url(#${patternId})`" />
            <svg x="-12" y="4" class="overflow-visible">
              <rect stroke-width="0" width="73" height="57" x="288" y="168" />
              <rect stroke-width="0" width="73" height="57" x="144" y="56" />
              <rect stroke-width="0" width="73" height="57" x="504" y="168" />
              <rect stroke-width="0" width="73" height="57" x="720" y="336" />
            </svg>
          </svg>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.background-container {
  position: fixed;
  inset: 0;
  z-index: -1;
  overflow: hidden;
}
</style>
