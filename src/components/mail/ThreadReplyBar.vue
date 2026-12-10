<script setup lang="ts">
import { computed, ref } from 'vue';
import { Reply, Trash2 } from 'lucide';
import AccountAvatar from '@/components/common/AccountAvatar.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import KeyCap from '@/components/ui/KeyCap.vue';
import { useShortcutHints } from '@/composables/useShortcutHints';
import { useToastClearance } from '@/composables/useToastClearance';

/*
 * The foot of the reader: who you would be answering, as whom, and one way
 * in. Not a composer — that is ComposerHost. With an unsent draft the bar is
 * the field with your words already in it: tinted, the draft's first line in
 * place of the prompt, and the same click (and `r`) resumes it, wherever in
 * the thread you are. The tint and your own words mark it as a draft.
 */
const props = withDefaults(defineProps<{
  recipient: string;
  identity: string;
  identityColor?: string | null;
  identityAvatar?: string | null;
  /** The draft this bar stands for, if the thread has one to resume. */
  draft?: { preview: string; savedAt: string; busy: boolean } | null;
}>(), {
  identityColor: null,
  identityAvatar: null,
  draft: null,
});

const emit = defineEmits<{
  reply: [];
  resume: [];
  discard: [];
}>();

const { hint } = useShortcutHints();
const replyHint = computed(() => hint('reply'));

// The bar ends the reader in the corner the toast stack starts in.
const barRef = ref<HTMLElement | null>(null);
useToastClearance(barRef);
</script>

<template>
  <div ref="barRef" class="reply-bar">
    <div class="reply-bar__frame" :class="{ 'reply-bar__frame--draft': props.draft }">
      <CardButton
        class="reply-bar__field"
        :aria-keyshortcuts="replyHint?.aria"
        :aria-label="props.draft ? $t('thread.draft.open', { name: props.recipient }) : undefined"
        :busy="props.draft?.busy"
        @click="props.draft ? emit('resume') : emit('reply')"
      >
        <span class="reply-bar__lead" aria-hidden="true">
          <AppIcon :icon="Reply" />
        </span>
        <template v-if="props.draft">
          <span class="reply-bar__preview" :class="{ 'reply-bar__preview--empty': !props.draft.preview }">
            {{ props.draft.preview || $t('thread.draft.empty') }}
          </span>
          <span class="reply-bar__saved" :title="$t('thread.draft.saved', { time: props.draft.savedAt })">{{ props.draft.savedAt }}</span>
        </template>
        <template v-else>
          <span class="reply-bar__prompt">
            {{ $t('thread.reply.to', { name: props.recipient }) }}
          </span>
          <!-- Which account answers: a fact to check before you start. -->
          <span v-if="props.identity" class="reply-bar__identity">
            <AccountAvatar :name="props.identity" :color="props.identityColor" :avatar="props.identityAvatar" :size="18" />
            <span class="reply-bar__identity-text">{{ $t('thread.reply.as', { identity: props.identity }) }}</span>
          </span>
        </template>
        <span v-if="replyHint" class="reply-bar__keys" aria-hidden="true">
          <KeyCap v-for="key in replyHint.keys" :key="key">{{ key }}</KeyCap>
        </span>
      </CardButton>
      <span v-if="props.draft" class="reply-bar__divider" aria-hidden="true" />
      <IconButton
        v-if="props.draft"
        class="reply-bar__discard"
        size="sm"
        tone="danger"
        :title="$t('mail.message.discardDraft')"
        :disabled="props.draft.busy"
        @click="emit('discard')"
      >
        <AppIcon :icon="Trash2" />
      </IconButton>
    </div>
  </div>
</template>

<style scoped>
.reply-bar {
  container-type: inline-size;
  /* The message layout's axes, see MessageBubble --message-text-inset. */
  --reply-lead: 40px;
  --reply-lead-gap: var(--space-3-5);
}

.reply-bar__frame {
  --reply-tint: var(--accent-primary);
  display: flex;
  align-items: center;
  height: 52px;
  border: var(--border-default);
  border-radius: var(--radius-lg);
  background: var(--bg-raised);
  box-shadow: var(--shadow-sm);
  transition:
    background var(--duration-fast) var(--ease-out),
    border-color var(--duration-fast) var(--ease-out);
}

.reply-bar__frame:hover {
  border-color: color-mix(in srgb, var(--reply-tint) 45%, var(--border-color));
  background: var(--bg-hover);
}

/* A draft is the reply already begun: the bar takes the accent it starts in. */
.reply-bar__frame--draft {
  border-color: color-mix(in srgb, var(--reply-tint) 50%, var(--border-color));
  background: color-mix(in srgb, var(--reply-tint) 10%, var(--bg-raised));
}

.reply-bar__frame--draft:hover {
  border-color: var(--reply-tint);
  background: color-mix(in srgb, var(--reply-tint) 15%, var(--bg-raised));
}

.reply-bar__field {
  flex: 1 1 auto;
  align-items: center;
  gap: var(--space-md);
  align-self: stretch;
  /* The lead slot starts on the avatar axis. */
  padding: 0 var(--space-md) 0 0;
  border-radius: inherit;
}

.reply-bar__field:focus-visible {
  outline: var(--border-focus);
  outline-offset: var(--focus-outline-offset);
}

/* As wide as an avatar, less the border, so the icon centres under the
   avatars above and the text begins where their names do. */
.reply-bar__lead {
  display: inline-flex;
  flex: 0 0 auto;
  align-items: center;
  justify-content: center;
  width: calc(var(--reply-lead) - 1px);
  margin-inline-end: calc(var(--reply-lead-gap) - var(--space-md));
  color: var(--text-tertiary);
  transition: color var(--duration-fast) var(--ease-out);
}

.reply-bar__frame:hover .reply-bar__lead,
.reply-bar__frame--draft .reply-bar__lead {
  color: var(--text-accent);
}

.reply-bar__prompt,
.reply-bar__preview {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--font-size-md);
}

.reply-bar__prompt {
  color: var(--text-tertiary);
}

.reply-bar__frame:hover .reply-bar__prompt {
  color: var(--text-secondary);
}

.reply-bar__preview {
  color: var(--text-primary);
}

.reply-bar__preview--empty {
  color: var(--text-tertiary);
  font-style: italic;
}

.reply-bar__saved {
  flex: 0 0 auto;
  color: var(--text-tertiary);
  font-size: var(--font-size-xs);
  white-space: nowrap;
}

/* The prompt gives way first; a long account name stops at half the field
   and ends in an ellipsis. */
.reply-bar__identity {
  display: inline-flex;
  align-items: center;
  gap: var(--space-sm);
  flex: 0 1 auto;
  min-width: 0;
  max-width: 50%;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.reply-bar__identity-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* A hairline parts the facts from the key, so they don't run into one. */
.reply-bar__keys {
  display: inline-flex;
  flex: 0 0 auto;
  align-items: center;
  gap: var(--space-2xs);
  padding-inline-start: var(--space-md);
  border-inline-start: 1px solid var(--border-color-muted);
}

/* Discard is the bar's second action: a hairline parts it from the keys,
   the way the keys are parted from the text. */
.reply-bar__divider {
  flex: 0 0 auto;
  align-self: center;
  width: 1px;
  height: 20px;
  background: var(--border-color-muted);
}

.reply-bar__discard {
  flex: 0 0 auto;
  margin-inline: var(--space-1-5) var(--space-sm);
}

/* A narrow reader keeps the draft's words; the time is in the composer. */
@container (max-width: 520px) {
  .reply-bar__saved {
    display: none;
  }
}
</style>
