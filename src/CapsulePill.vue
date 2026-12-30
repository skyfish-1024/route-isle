<script setup>
import { ref } from 'vue'
import { ChevronDown } from '@lucide/vue'
import { formatBytes } from './utils/format'

defineProps({
  running: Boolean,
  expanded: Boolean,
  dragging: Boolean,
  uploadRate: { type: Number, default: 0 },
  downloadRate: { type: Number, default: 0 },
})

const buttonRef = ref(null)

defineExpose({
  get el() {
    return buttonRef.value
  },
})
</script>

<template>
  <button
    ref="buttonRef"
    class="island"
    :class="{ 'is-dragging': dragging }"
    :aria-expanded="expanded"
  >
    <span class="capsule-brand">
      <span class="mark" :class="{ running }" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none" stroke-linecap="round" stroke-linejoin="round">
          <path class="branch-low" d="M10.2 12C13.6 12 14.2 17.2 18.8 17.2" stroke-width="2.3" />
          <path class="branch-high" d="M10.2 12C13.6 12 14.2 6.8 18.8 6.8" stroke-width="2.4" />
          <path class="trunk" d="M3.8 12H10.2" stroke-width="2.4" />
          <circle class="node-high" cx="18.8" cy="6.8" r="2.3" />
          <circle class="node-low" cx="18.8" cy="17.2" r="2.0" />
          <circle class="node-root" cx="10.2" cy="12" r="2.2" />
        </svg>
      </span>
      <strong>分流岛</strong>
    </span>
    <span class="state" :class="{ running }" aria-hidden="true"><i></i></span>
    <span class="capsule-right">
      <span class="capsule-rate">
        <template v-if="running">
          <span>↑ {{ formatBytes(uploadRate) }}/s</span>
          <span>↓ {{ formatBytes(downloadRate) }}/s</span>
        </template>
        <span v-else class="capsule-idle">未启用</span>
      </span>
      <ChevronDown class="chevron" :size="13" aria-hidden="true" />
    </span>
  </button>
</template>
