<script setup lang="ts">
import { computed } from 'vue';
import { Ban, Check, ChevronDown, Globe, User } from 'lucide';
import Avatar from '@/components/common/Avatar.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import CountBadge from '@/components/ui/CountBadge.vue';
import type { NewSenderDomainSuggestion, NewSenderGroup, NewSenderStack } from '@/stores/threads';
import {
  hiddenNewSenderCount,
  newSenderFooter,
  newSenderNames,
  visibleNewSenders,
} from '@/utils/newSenderStack';
import { detectSenderSpoofing } from '@/utils/senderSpoofing';

/**
 * The new-sender review as a section of the list: one banner line, and while
 * expanded the newest sender rows with Allow and Block. The list sets the
 * section's height; the rows' own come from `--thread-row-h`, `--review-row-h`,
 * `--review-banner-h` and `--card-header-h`, bound on the list's scroller.
 */
const props = defineProps<{
  stack: NewSenderStack;
  expanded: boolean;
  /** The first-run "allow everyone already here" is done. */
  setupComplete: boolean;
  /** Phone type scale: the section's padding tightens. */
  compact: boolean;
  keyboardNavigationActive?: boolean;
  focusedTargetKey?: string;
}>();

const emit = defineEmits<{
  toggle: [];
  openAll: [];
  acceptExisting: [];
  acceptDomain: [suggestion: NewSenderDomainSuggestion];
  senderAction: [payload: { sender: NewSenderGroup; action: 'accept' | 'block' }];
  activateSender: [sender: NewSenderGroup];
}>();

const footer = computed(() => newSenderFooter(props.stack, props.setupComplete));
// Checked here, not in the list projection: the confusables table stays out of startup.
const spoofing = computed(() => new Map(visibleNewSenders(props.stack, props.expanded)
  .map((sender) => [sender.id, detectSenderSpoofing(sender.displayName, sender.senderEmail)?.text ?? null])));
</script>

<template>
<section
  class="review-section bg-list px-2"
  :class="compact ? 'py-1' : 'py-2'"
  :aria-label="$t('thread.newSenders.title')"
>
  <!-- On the phone the review is a list row like the mail below it,
       not a card: the card's chrome cost a row of mail. -->
  <article class="review-card overflow-hidden rounded-xl" :class="{ 'pb-1': expanded }">
    <!-- Collapsed, the review is this one line: who is waiting and
         the way in. The rows open in place; the page holds them all. -->
    <div class="review-card__banner flex h-[var(--review-banner-h)] items-center gap-1 pr-1.5">
      <CardButton
        class="review-card__toggle flex h-full min-w-0 flex-1 cursor-pointer items-center gap-1.5 border-0 bg-transparent pl-3 text-left"
        :class="{ 'list-target--keyboard-focused': keyboardNavigationActive && focusedTargetKey === `new-senders:${stack.id}` }"
        :data-list-target-key="`new-senders:${stack.id}`"
        :title="expanded ? $t('thread.newSenders.collapse') : $t('thread.newSenders.expand')"
        :aria-expanded="expanded ? 'true' : 'false'"
        @click="emit('toggle')"
      >
        <AppIcon :icon="User" size="lg" class="review-card__glyph shrink-0" />
        <h3 class="m-0 shrink-0 text-sm font-strong text-primary">{{ stack.label }}</h3>
        <span class="shrink-0 pt-px text-2xs font-semibold text-tertiary tabular-nums">{{ stack.count }}</span>
        <span class="review-card__preview min-w-0 truncate pl-1 text-xs text-tertiary">{{ newSenderNames(stack) }}</span>
        <AppIcon :icon="ChevronDown" size="sm" class="review-card__chevron ml-auto shrink-0 text-tertiary" :class="{ 'review-card__chevron--open': expanded }" />
      </CardButton>
      <AppButton
        class="review-card__open"
        :title="$t('thread.newSenders.showAll')"
        @click="emit('openAll')"
        variant="soft"
        size="sm"
      >
        {{ $t('thread.newSenders.review') }}
      </AppButton>
    </div>

    <template v-if="expanded">
      <div
        v-for="sender in visibleNewSenders(stack, expanded)"
        :key="sender.id"
        class="flex h-[var(--thread-row-h)] items-center px-1"
      >
        <article
          class="review-card__row grid h-[var(--review-row-h)] w-full grid-cols-[minmax(0,1fr)_auto] items-center gap-3 rounded-lg px-2 transition-colors"
          :class="{ 'list-target--keyboard-focused': keyboardNavigationActive && focusedTargetKey === `new-sender:${sender.id}` }"
        >
          <!-- The row's own button; Allow and Block are its siblings, so
               their keys never reach it. -->
          <CardButton
            class="review-card__sender grid h-full min-w-0 cursor-pointer grid-cols-[36px_minmax(0,1fr)] items-center gap-3 rounded-lg border-0 bg-transparent text-left"
            :data-list-target-key="`new-sender:${sender.id}`"
            @click="emit('activateSender', sender)"
          >
            <Avatar :name="sender.senderName" :email="sender.senderEmail" :size="36" />
            <span class="block min-w-0 text-left">
              <span class="flex min-w-0 items-center gap-1.5">
                <span class="min-w-0 truncate text-md font-strong text-primary">{{ sender.senderName }}</span>
                <CountBadge v-if="sender.count > 1" :value="sender.count" />
              </span>
              <span class="mt-0.5 block truncate text-xs text-secondary" :title="sender.senderEmail">{{ sender.senderEmail }}</span>
              <span
                class="mt-0.5 block truncate text-xs"
                :class="spoofing.get(sender.id) ? 'font-medium text-accent-red' : 'text-tertiary'"
              >
                {{ spoofing.get(sender.id) || sender.subject || sender.previewText }}
              </span>
            </span>
          </CardButton>

          <!-- Stacked in their own column, so the identity keeps
               the full width of the row for name, address and subject. -->
          <div class="new-sender-actions grid shrink-0 gap-1">
            <AppButton
              class="new-sender-actions__allow"
              :title="$t('thread.newSenders.allowTitle')"
              @click="emit('senderAction', { sender, action: 'accept' })"
              variant="secondary"
              size="sm"
            >
              <template #icon>
                <AppIcon :icon="Check" size="sm" />
              </template>
              {{ $t('thread.newSenders.allow') }}
            </AppButton>
            <AppButton
              class="new-sender-actions__block"
              :title="$t('thread.actions.blockSender')"
              @click="emit('senderAction', { sender, action: 'block' })"
              variant="secondary"
              size="sm"
            >
              <template #icon>
                <AppIcon :icon="Ban" size="sm" />
              </template>
              {{ $t('common.block') }}
            </AppButton>
          </div>
        </article>
      </div>

      <CardButton
        v-if="stack.domainSuggestion"
        class="review-card__more relative mx-1 flex h-[var(--card-header-h)] w-[calc(100%-8px)] min-w-0 cursor-pointer items-center gap-1.5 rounded-lg border-0 bg-transparent px-2 text-xs font-semibold"
        :title="$t('thread.newSenders.allowDomainTitle', { domain: stack.domainSuggestion.domain })"
        @click="emit('acceptDomain', stack.domainSuggestion)"
      >
        <AppIcon :icon="Globe" size="sm" class="shrink-0" />
        <span class="min-w-0 truncate">{{ $t('thread.newSenders.allowDomain', { domain: stack.domainSuggestion.domain }) }}</span>
        <span class="shrink-0 font-medium tabular-nums opacity-70">{{ $t('thread.newSenders.senderCount', { count: stack.domainSuggestion.senderCount }) }}</span>
      </CardButton>
      <div
        v-if="footer.more"
        class="flex h-[var(--card-header-h)] items-center gap-2 px-1"
      >
        <CardButton
          v-if="hiddenNewSenderCount(stack) > 0"
          class="review-card__more flex h-full min-w-0 cursor-pointer items-center rounded-lg border-0 bg-transparent px-2 text-xs font-semibold"
          @click="emit('openAll')"
        >
          {{ $t('thread.newSenders.moreSenders', { count: hiddenNewSenderCount(stack) }) }}
        </CardButton>
        <AppButton
          v-if="!setupComplete"
          class="review-card__setup ml-auto"
          :title="$t('thread.newSenders.acceptExistingTitle')"
          @click="emit('acceptExisting')"
          variant="ghost"
          size="sm"
        >
          {{ $t('thread.newSenders.acceptExisting', stack.count) }}
        </AppButton>
      </div>
    </template>
  </article>
</section>
</template>

<style scoped>
@container (max-width: 440px) {
  .review-card__preview { display: none; }
}

/* The phone's review is a list row: no padding, no surface, a hairline under
   it, the accent on the glyph and on Review. */
.thread-list--phone .review-section {
  padding-block: 0;
  box-shadow: inset 0 -1px 0 var(--border-color-muted);
}

.thread-list--phone .review-card {
  border-radius: 0;
  background: none;
  box-shadow: none;
}

.thread-list--phone .review-card__banner {
  padding-right: 0;
}

/* Review as a text action the full height of the row: the thumb target is
   the row's 48px, not a 30px pill. */
.thread-list--phone .review-card__open {
  height: 100%;
  padding-inline: var(--space-md);
  border-radius: var(--radius-md);
  background: none;
  color: var(--text-accent);
  font-size: var(--font-size-sm);
}

/* The one triage card in the list, and a quiet one: the collection fill with
   a hairline, the accent only on the glyph. */
.review-card {
  background: var(--bg-stack);
  box-shadow: inset 0 0 0 1px var(--border-color-muted);
}

.review-card__toggle {
  border-radius: var(--radius-md);
}

.review-card__glyph {
  color: var(--text-accent);
}

.review-card__chevron {
  transition: transform var(--duration-fast) var(--ease-out);
}

.review-card__chevron--open {
  transform: rotate(180deg);
}

/* Touch: the chevron at the far end of the toggle sat a few pixels from
   Review, so a thumb aimed at one hit the other. It moves beside the count,
   where it reads as part of the title the whole row toggles, and a clear gap
   separates the row from Review, whose own hit area is 44px tall. */
@media (pointer: coarse) {
  .review-card__banner {
    gap: var(--space-md);
  }

  .review-card__chevron {
    margin-left: 0;
  }
}

.review-card__setup {
  color: var(--text-accent);
}

.review-card__more {
  color: var(--text-tertiary);
  transition: background-color var(--duration-fast) var(--ease-out), color var(--duration-fast) var(--ease-out);
}

.new-sender-actions__allow :deep(svg) {
  color: var(--text-accent);
}

.new-sender-actions__block :deep(svg) {
  color: var(--accent-red-soft);
}

@media (hover: hover) {
  .review-card__row:hover {
    background: var(--bg-stack-hover);
  }

  .review-card__more:hover {
    background: var(--bg-stack-hover);
    color: var(--text-primary);
  }
}
</style>

<style scoped src="./threadListTarget.css"></style>
