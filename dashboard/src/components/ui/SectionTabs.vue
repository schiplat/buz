<script setup lang="ts">
import type { Component } from 'vue'

/** Shared section navigation — the segmented pill used to switch between
 *  sibling pages of one domain (Runners ↔ Sandbox hosts).
 *
 *  The original RunnersFleet pill, kept as-is apart from one change: the
 *  track background is the solid `bg-muted` (was `muted/40`), so the switch
 *  reads as a real control instead of fading into the page. Segments may
 *  carry an icon and a small count badge.
 *
 *  Drives routing from the outside: `v-model` is the active key, the parent
 *  maps keys to routes (see RunnersFleet). */
export interface SectionTab {
  /** Stable key (usually the route name). */
  key: string
  label: string
  icon?: Component
  /** Small count shown after the label (e.g. enrolled hosts). */
  badge?: string | number
  /** Badge tone; `warning` when the count wants attention (pending queue). */
  badgeTone?: 'neutral' | 'warning'
  /** Optional hover tooltip (e.g. live setup progress). */
  title?: string
}

defineProps<{
  tabs: SectionTab[]
  modelValue: string
  ariaLabel?: string
}>()

defineEmits<{ 'update:modelValue': [key: string] }>()
</script>

<template>
  <div
    class="inline-flex w-fit items-center gap-4"
    role="tablist"
    :aria-label="ariaLabel"
  >
    <button
      v-for="tab in tabs"
      :key="tab.key"
      type="button"
      role="tab"
      class="inline-flex cursor-pointer items-center gap-1.5 border-b-2 pb-2 pt-1 text-sm transition-colors"
      :class="
        modelValue === tab.key
          ? 'border-foreground font-semibold text-foreground'
          : 'border-transparent text-muted-foreground hover:text-foreground'
      "
      :aria-selected="modelValue === tab.key"
      :title="tab.title"
      @click="$emit('update:modelValue', tab.key)"
    >
      <component :is="tab.icon" v-if="tab.icon" class="h-3.5 w-3.5" />
      {{ tab.label }}
      <span
        v-if="tab.badge !== undefined && tab.badge !== ''"
        class="rounded-full px-1.5 py-px text-[11px] font-bold"
        :class="
          tab.badgeTone === 'warning'
            ? 'bg-warning/10 text-warning dark:text-warning'
            : 'bg-muted text-muted-foreground'
        "
      >{{ tab.badge }}</span>
    </button>
  </div>
</template>

