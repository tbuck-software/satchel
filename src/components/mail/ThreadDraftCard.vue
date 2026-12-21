<script setup lang="ts">
import { computed, ref } from 'vue';
import { FilePen, SquarePen, Trash2 } from 'lucide';
import type { Message, Participant } from '@/types/mail';
import AccountAvatar from '@/components/common/AccountAvatar.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import ErrorState from '@/components/ui/ErrorState.vue';
import EmailRenderer from './EmailRenderer.vue';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { useToastClearance } from '@/composables/useToastClearance';
import { draftPreviewText } from '@/utils/draftPreview';
import { formatMessageTimestamp } from '@/utils/listTime';

/*
 * An unsent draft in the conversation: the whole of it, laid out the way it
 * would go out — who it is for, the subject, every line written so far — on
 * a tinted card that says it has not been sent. It is not a message, so it
 * does not take the message layout (avatar, sender line), and it is the only
 * way back into the draft: no reply bar under it offers the same draft again.
 * A new mail's draft is the whole thread; a reply's sits under the messages
 * it answers. The body goes through the reader's isolated renderer, never
 * into this document.
 */
const props = withDefaults(defineProps<{
  message: Message;
  /** Who the draft is addressed to, by the name the thread knows them under. */
  recipient: string;
  /** A recipient's name as the thread knows it; the address without one. */
  participantName?: (person: Participant) => string;
  /** The identity it would go out as, when that is worth saying. */
  identity?: string;
  identityColor?: string | null;
  identityAvatar?: string | null;
  /** A discard is already running. */
  busy?: boolean;
  keyboardFocused?: boolean;
}>(), {
  participantName: (person: Participant) => person.name?.trim() || person.email,
  identity: '',
  identityColor: null,
  identityAvatar: null,
  busy: false,
  keyboardFocused: false,
});

const emit = defineEmits<{
  edit: [];
  retry: [];
  discard: [];
  focus: [];
}>();

function editDraft() {
  if (!props.message.contentError) emit('edit');
}
const savedAt = computed(() => formatMessageTimestamp(props.message.timestamp));
const names = (people: Participant[] | undefined) => (people ?? [])
  .filter((person) => person.email.trim() || person.name?.trim())
  .map((person) => props.participantName(person))
  .join(', ');
const toLine = computed(() => names(props.message.to));
const ccLine = computed(() => names(props.message.cc));
const hasBody = computed(() => Boolean(props.message.bodyText.trim() || props.message.bodyHtml?.trim()));
const bodyPending = computed(() => props.message.bodyLoaded === false);
// Until the body arrives the row's own text stands in for it.
const pendingPreview = computed(() => draftPreviewText(props.message));
// Each saved revision is another document; a shared cache would show the last one read.
const bodyCacheKey = computed(() => `${props.message.id}:draft:${props.message.timestamp}`);

// In place of the reply bar, the card ends the reader in the toast stack's corner.
const cardRef = ref<HTMLElement | null>(null);
useToastClearance(cardRef);
</script>

<template>
  <article
    ref="cardRef"
    class="draft-card"
    :class="{ 'draft-card--keyboard-focused': props.keyboardFocused }"
    :data-thread-message-id="props.message.id"
    :aria-busy="props.busy || undefined"
    tabindex="-1"
    @pointerdown="emit('focus')"
  >
    <ErrorState
      v-if="props.message.contentError"
      :title="$t('drafts.unavailable')"
      :detail="backendErrorLabel(props.message.contentError)"
      :busy="props.busy"
      @retry="emit('retry')"
    />
    <template v-else>
      <!-- The envelope opens the draft; the body below stays readable and
           selectable like any message. -->
      <CardButton
        class="draft-card__envelope"
        :aria-label="props.recipient ? $t('thread.draft.open', { name: props.recipient }) : $t('thread.draft.openUnaddressed')"
        @click="editDraft"
      >
        <span class="draft-card__head">
          <span class="draft-card__label">
            <AppIcon :icon="FilePen" size="sm" />
            {{ $t('mail.message.draftNotSent') }}
          </span>
          <span class="draft-card__saved">{{ $t('thread.draft.saved', { time: savedAt }) }}</span>
        </span>
        <span class="draft-card__fields">
          <span class="draft-card__field">
            <span class="draft-card__key">{{ $t('common.to') }}</span>
            <span
              class="draft-card__value draft-card__recipients"
              :class="{ 'draft-card__value--empty': !toLine }"
            >{{ toLine || $t('thread.draft.noRecipients') }}</span>
          </span>
          <span v-if="ccLine" class="draft-card__field">
            <span class="draft-card__key">{{ $t('common.cc') }}</span>
            <span class="draft-card__value">{{ ccLine }}</span>
          </span>
          <span v-if="props.identity" class="draft-card__field">
            <span class="draft-card__key">{{ $t('common.from') }}</span>
            <span class="draft-card__value draft-card__identity">
              <AccountAvatar :name="props.identity" :color="props.identityColor" :avatar="props.identityAvatar" :size="16" />
              {{ props.identity }}
            </span>
          </span>
          <span class="draft-card__field">
            <span class="draft-card__key">{{ $t('common.subject') }}</span>
            <span
              class="draft-card__value draft-card__subject"
              :class="{ 'draft-card__value--empty': !props.message.subject.trim() }"
            >{{ props.message.subject.trim() || $t('thread.row.noSubject') }}</span>
          </span>
        </span>
      </CardButton>
      <div class="draft-card__content">
        <p v-if="bodyPending" class="draft-card__pending">{{ pendingPreview }}</p>
        <p v-else-if="!hasBody" class="draft-card__empty">{{ $t('thread.draft.empty') }}</p>
        <EmailRenderer
          v-else
          class="draft-card__body"
          :html="props.message.bodyHtml"
          :text="props.message.bodyText"
          :attachments="props.message.attachments"
          :normalize-quotes="true"
          :show-view-mode-toggle="false"
          :cache-key="bodyCacheKey"
        />
      </div>
    </template>
    <!-- The row's empty stretch belongs to the card as well. -->
    <div class="draft-card__actions" @click.self="editDraft">
      <AppButton variant="primary" size="sm" :disabled="Boolean(props.message.contentError)" @click="editDraft">
        <template #icon>
          <AppIcon :icon="SquarePen" />
        </template>
        {{ $t('thread.draft.continueEditing') }}
      </AppButton>
      <AppButton
        variant="ghost"
        size="sm"
        :disabled="props.busy"
        :title="$t('mail.message.discardDraft')"
        @click="emit('discard')"
      >
        <template #icon>
          <AppIcon :icon="Trash2" />
        </template>
        {{ $t('common.discard') }}
      </AppButton>
    </div>
  </article>
</template>

<style scoped>
/* The reading column's edges, in the draft tint: unmistakably not a message. */
.draft-card {
  container: draft-card / inline-size;
  margin-top: var(--space-5);
  border: 1px solid color-mix(in srgb, var(--accent-primary) 40%, var(--border-color));
  border-radius: var(--radius-lg);
  background: color-mix(in srgb, var(--accent-primary) 6%, var(--bg-raised));
  transition: border-color var(--duration-fast) var(--ease-out);
}

.draft-card + .draft-card {
  margin-top: var(--space-md);
}

.draft-card:hover {
  border-color: var(--accent-primary);
}

.draft-card:focus-visible,
.draft-card--keyboard-focused {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

.draft-card__envelope {
  flex-direction: column;
  gap: var(--space-md);
  width: 100%;
  padding: var(--space-lg) var(--space-lg) var(--space-md);
  border-bottom: 1px solid color-mix(in srgb, var(--accent-primary) 20%, var(--border-color-muted));
  border-radius: var(--radius-lg) var(--radius-lg) 0 0;
  transition: background var(--duration-fast) var(--ease-out);
}

.draft-card__envelope:hover {
  background: color-mix(in srgb, var(--accent-primary) 7%, transparent);
}

.draft-card__envelope:focus-visible {
  outline: var(--border-focus);
  outline-offset: calc(-1 * var(--focus-outline-offset));
}

.draft-card__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-xs) var(--space-md);
  width: 100%;
  font-size: var(--font-size-xs);
}

.draft-card__label {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1-5);
  color: var(--text-accent);
  font-size: var(--font-size-3xs);
  font-weight: var(--weight-semibold);
  letter-spacing: 0.04em;
  text-transform: uppercase;
}

.draft-card__saved {
  margin-inline-start: auto;
  color: var(--text-secondary);
  white-space: nowrap;
}

/* The envelope as a composer shows it: one labelled line per field. */
.draft-card__fields {
  display: grid;
  grid-template-columns: max-content minmax(0, 1fr);
  gap: var(--space-xs) var(--space-md);
  width: 100%;
  font-size: var(--font-size-sm);
}

.draft-card__field {
  display: contents;
}

.draft-card__key {
  color: var(--text-tertiary);
}

.draft-card__value {
  min-width: 0;
  color: var(--text-primary);
  overflow-wrap: anywhere;
}

.draft-card__recipients {
  font-weight: var(--weight-medium);
}

.draft-card__subject {
  font-weight: var(--weight-semibold);
}

.draft-card__value--empty {
  color: var(--text-tertiary);
  font-style: italic;
  font-weight: var(--weight-regular);
}

.draft-card__identity {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1-5);
}

/* The body in full: the reader's renderer, on the card's own surface. The
   card's edge is its inset, so a phone's mail does not step out past it. */
.draft-card__content {
  --reader-inline-inset: 0px;
  padding: var(--space-md) var(--space-lg) var(--space-sm);
}

.draft-card__pending,
.draft-card__empty {
  margin: 0;
  color: var(--text-primary);
  font-size: var(--font-size-md);
  line-height: 1.55;
  white-space: pre-line;
  overflow-wrap: anywhere;
}

.draft-card__pending {
  color: var(--text-secondary);
}

.draft-card__empty {
  color: var(--text-tertiary);
  font-style: italic;
}

.draft-card__actions {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
  padding: var(--space-sm) var(--space-lg) var(--space-lg);
  cursor: pointer;
}

/* A narrow reader: the saved time takes its own line instead of running into
   the label. */
@container draft-card (max-width: 560px) {
  .draft-card__saved {
    flex-basis: 100%;
    margin-inline-start: 0;
  }
}

/* A phone has a 16px gutter and a narrow line. */
@media (max-width: 480px) {
  .draft-card__envelope {
    padding: var(--space-md) var(--space-md) var(--space-sm);
  }

  .draft-card__content {
    padding: var(--space-sm) var(--space-md);
  }

  .draft-card__actions {
    padding: var(--space-sm) var(--space-md) var(--space-md);
  }
}
</style>
