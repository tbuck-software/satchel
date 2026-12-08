<script setup lang="ts">
import { ref, watch } from 'vue';
import AppButton from '@/components/ui/AppButton.vue';
import ModalShell from '@/components/ui/ModalShell.vue';
import { useDismissableOnTop } from '@/composables/useDismissable';
import { useRecurrenceScope, type RecurrenceScope } from '@/composables/useRecurrenceScope';

/** "This event / this and following / all events" for an edit or a deletion. */
const { state, answer } = useRecurrenceScope();
const choice = ref<RecurrenceScope>('this');

const SCOPES: RecurrenceScope[] = ['this', 'following', 'all'];

watch(() => state.pending, (pending) => {
  if (pending) choice.value = 'this';
});

useDismissableOnTop(() => state.pending !== null, () => answer(null));
</script>

<template>
  <Teleport to="body">
    <ModalShell
      v-if="state.pending"
      class="scope-shell"
      :label="state.pending.action === 'delete' ? $t('calendar.scope.deleteTitle') : $t('calendar.scope.editTitle')"
      width="420px"
      height="auto"
      @dismiss="answer(null)"
    >
      <form class="scope" @submit.prevent="answer(choice)">
        <h2 class="scope__title">
          {{ state.pending.action === 'delete' ? $t('calendar.scope.deleteTitle') : $t('calendar.scope.editTitle') }}
        </h2>
        <fieldset class="scope__options">
          <legend class="scope__legend">{{ $t('calendar.scope.legend') }}</legend>
          <label v-for="scope in SCOPES" :key="scope" class="scope__option">
            <input
              v-model="choice"
              type="radio"
              name="recurrence-scope"
              :value="scope"
              :autofocus="scope === 'this'"
            />
            <span class="scope__label">
              <span v-if="scope === 'this'">{{ $t('calendar.scope.this') }}</span>
              <span v-else-if="scope === 'following'">{{ $t('calendar.scope.following') }}</span>
              <span v-else>{{ $t('calendar.scope.all') }}</span>
              <small v-if="scope === 'this'">{{ $t('calendar.scope.thisHint') }}</small>
              <small v-else-if="scope === 'following'">{{ $t('calendar.scope.followingHint') }}</small>
              <small v-else>{{ $t('calendar.scope.allHint') }}</small>
              <small
                v-if="scope === 'following' && state.pending.action === 'edit' && (state.pending.source === 'google' || state.pending.source === 'outlook')"
              >{{ $t('calendar.scope.followingCaveat') }}</small>
            </span>
          </label>
        </fieldset>
        <footer class="scope__actions">
          <AppButton variant="ghost" type="button" @click="answer(null)">{{ $t('common.cancel') }}</AppButton>
          <AppButton :variant="state.pending.action === 'delete' ? 'danger' : 'primary'" type="submit">
            {{ state.pending.action === 'delete' ? $t('common.delete') : $t('common.save') }}
          </AppButton>
        </footer>
      </form>
    </ModalShell>
  </Teleport>
</template>

<style scoped>
/* The event editor sits at 1000; the question about it must open above it. */
.scope-shell {
  z-index: 1100;
}

.scope {
  display: grid;
  gap: var(--space-md);
  padding: var(--space-xl);
}

.scope__title {
  margin: 0;
  font-size: var(--font-size-lg);
  font-weight: var(--weight-bold);
}

.scope__options {
  display: grid;
  gap: var(--space-sm);
  margin: 0;
  border: 0;
  padding: 0;
}

.scope__legend {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip: rect(0 0 0 0);
}

.scope__option {
  display: flex;
  align-items: flex-start;
  gap: var(--space-sm);
  border: var(--border-default);
  border-radius: var(--radius-md);
  padding: var(--space-sm) var(--space-md);
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  cursor: pointer;
}

.scope__option:has(input:checked) {
  background: var(--bg-raised);
}

.scope__option:focus-within {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.scope__label {
  display: grid;
  gap: var(--space-2xs);
}

.scope__label small {
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
}

.scope__actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-sm);
}
</style>
