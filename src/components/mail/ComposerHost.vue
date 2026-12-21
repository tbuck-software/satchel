<script setup lang="ts">
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import AppIcon from '@/components/ui/AppIcon.vue';
import { ChevronLeft, Maximize2, Minimize2, SquareArrowOutUpRight, X } from 'lucide';
import IconButton from '@/components/ui/IconButton.vue';
import { computed, nextTick, onBeforeUnmount, onMounted, provide, ref, watch } from 'vue';
import { COMPOSER_CHROME_SLOT } from '@/components/mail/composerChrome';
import { useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import ComposeView from '@/views/ComposeView.vue';
import {
  holdsOnlyCopy,
  useComposerStore,
  type ComposerReplaceOutcome,
  type ComposerRequest,
} from '@/stores/composer';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { useConfirm } from '@/composables/useConfirm';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { COMPOSER_DEFAULT_SIZE, COMPOSER_MINIMUM_SIZE, COMPOSER_DOCK_GAP, fitComposerRect, dockComposerRect, resizeComposerRect, type ResizeDirection } from '@/utils/composerGeometry';
import { useComposeWindow } from '@/composables/useComposeWindow';
import type { DraftSaveOptions } from '@/composables/useComposerDraftPersistence';
import { useToastClearance, refreshToastClearance } from '@/composables/useToastClearance';

interface ComposeViewHandle {
  persistDraft: (options?: DraftSaveOptions) => Promise<string | null>;
  shouldConfirmClose: () => boolean;
  closeWithoutSaving: () => Promise<void>;
  currentDraftId: () => string | null;
  hasSavedDraft: () => boolean;
  draftConflict: () => boolean;
  confirmLeaveAfterConflict: () => Promise<boolean>;
}

const GAP = COMPOSER_DOCK_GAP;
const RESIZE_DIRECTIONS: ResizeDirection[] = ['n', 'ne', 'e', 'se', 's', 'sw', 'w', 'nw'];
/** Long enough to notice the toast and change your mind about the draft. */
const UNDO_TIMEOUT_MS = 9000;

const { t } = useI18n();
const composer = useComposerStore();
const toast = useToast();
const confirm = useConfirm();
const ui = useUiStore();
/** The phone bar's end, filled by ComposeView with the sender and Send. */
const chromeSlotRef = ref<HTMLElement | null>(null);
provide(COMPOSER_CHROME_SLOT, chromeSlotRef);
const router = useRouter();
const composeWindow = useComposeWindow(router);
const layerRef = ref<HTMLElement | null>(null);
const windowRef = ref<HTMLElement | null>(null);
useToastClearance(windowRef);
const formRef = ref<ComposeViewHandle | null>(null);
const width = ref<number>(COMPOSER_DEFAULT_SIZE.width);
const height = ref<number>(COMPOSER_DEFAULT_SIZE.height);
const x = ref(GAP);
const y = ref(GAP);
const maximized = ref(false);
const dragging = ref(false);
const resizing = ref(false);
const resizeDirection = ref<ResizeDirection>('se');
// Geometry belongs to this open composer. Closing resets the next message to
// the bottom-right dock; dragging or resizing only affects the current message.
const manuallyPlaced = ref(false);
const popoutError = ref('');
const closeBusy = ref(false);
/** The failure toast of the last close attempt; a retry replaces it rather than stacking. */
let closeFailureToast: string | null = null;

/** A close got through; an older "could not be saved" would now be wrong. */
function clearCloseFailure() {
  if (closeFailureToast) toast.dismiss(closeFailureToast);
  closeFailureToast = null;
}

let pointerId: number | null = null;
let startPointerX = 0;
let startPointerY = 0;
let startX = 0;
let startY = 0;
let startWidth = 0;
let startHeight = 0;

const request = computed(() => composer.request);

// The composer is modal in practice: it covers the app, Escape leaves it, and
// `data-composer-surface` already keeps the global single-key shortcuts out.
// Tabbing out of it landed in the thread list underneath, where every keystroke
// then meant something else. ComposeView picks the field it starts in.
const trap = useFocusTrap(windowRef, {
  isOpen: () => composer.isOpen,
  moveFocusIn: () => false,
});
// The desktop window carries the subject, as a window title would.
const composerHeading = computed(() => composer.title);
const windowStyle = computed(() => {
  if (maximized.value || ui.isMobile) {
    return {
      inset: ui.isMobile ? '0' : `${GAP}px`,
    };
  }
  return {
    width: `${width.value}px`,
    height: `${height.value}px`,
    transform: `translate3d(${x.value}px, ${y.value}px, 0)`,
  };
});

function layerBounds() {
  const rect = layerRef.value?.getBoundingClientRect();
  return {
    width: rect?.width || window.innerWidth,
    height: rect?.height || window.innerHeight,
  };
}

function fitIntoLayer() {
  const next = fitComposerRect(
    { x: x.value, y: y.value, width: width.value, height: height.value },
    layerBounds(),
    COMPOSER_MINIMUM_SIZE,
  );
  ({ x: x.value, y: y.value, width: width.value, height: height.value } = next);
}

/** The reading pane the window docks in; views mark it `data-composer-dock`. */
function dockPane() {
  return Array.from(document.querySelectorAll('[data-composer-dock]'))
    .find((element) => element.getBoundingClientRect().width > 0) ?? null;
}

function dockColumn() {
  const layer = layerRef.value?.getBoundingClientRect();
  const pane = dockPane()?.getBoundingClientRect();
  if (!layer || !pane) return undefined;
  return { left: pane.left - layer.left, right: pane.right - layer.left };
}

function placeInitially() {
  observeDock();
  const next = dockComposerRect(layerBounds(), COMPOSER_DEFAULT_SIZE, COMPOSER_MINIMUM_SIZE, GAP, dockColumn());
  ({ x: x.value, y: y.value, width: width.value, height: height.value } = next);
}

function beginDrag(event: PointerEvent) {
  if (maximized.value || ui.isMobile || event.button !== 0 || pointerId !== null || (event.target as HTMLElement).closest('button')) return;
  event.preventDefault();
  dragging.value = true;
  startPointerX = event.clientX;
  startPointerY = event.clientY;
  startX = x.value;
  startY = y.value;
  window.addEventListener('pointermove', moveDrag);
  trackPointer(event.pointerId);
}

function moveDrag(event: PointerEvent) {
  if (event.pointerId !== pointerId) return;
  const bounds = layerBounds();
  x.value = Math.max(0, Math.min(startX + event.clientX - startPointerX, bounds.width - width.value));
  y.value = Math.max(0, Math.min(startY + event.clientY - startPointerY, bounds.height - height.value));
}

function beginResize(event: PointerEvent, direction: ResizeDirection) {
  if (maximized.value || ui.isMobile || event.button !== 0 || pointerId !== null) return;
  event.preventDefault();
  resizing.value = true;
  resizeDirection.value = direction;
  startPointerX = event.clientX;
  startPointerY = event.clientY;
  startX = x.value;
  startY = y.value;
  startWidth = width.value;
  startHeight = height.value;
  window.addEventListener('pointermove', moveResize);
  trackPointer(event.pointerId);
}

function moveResize(event: PointerEvent) {
  if (event.pointerId !== pointerId) return;
  const next = resizeComposerRect(
    { x: startX, y: startY, width: startWidth, height: startHeight },
    resizeDirection.value,
    event.clientX - startPointerX,
    event.clientY - startPointerY,
    layerBounds(),
    COMPOSER_MINIMUM_SIZE,
  );
  x.value = next.x;
  y.value = next.y;
  width.value = next.width;
  height.value = next.height;
}

function trackPointer(id: number) {
  pointerId = id;
  window.addEventListener('pointerup', endPointer);
  window.addEventListener('pointercancel', endPointer);
  window.addEventListener('blur', endWindowInteraction);
}

function endPointer(event: PointerEvent) {
  if (event.pointerId === pointerId) endWindowInteraction();
}

function endWindowInteraction() {
  if (pointerId === null) return;
  pointerId = null;
  if (resizing.value) fitIntoLayer();
  resizing.value = false;
  dragging.value = false;
  manuallyPlaced.value = true;
  window.removeEventListener('pointermove', moveDrag);
  window.removeEventListener('pointermove', moveResize);
  window.removeEventListener('pointerup', endPointer);
  window.removeEventListener('pointercancel', endPointer);
  window.removeEventListener('blur', endWindowInteraction);
}

/**
 * Closing keeps the work instead of asking about it. The composer already
 * autosaves every ten seconds, so by the time anyone clicks the X the draft is
 * usually on disk already — the dialog was asking about something that had
 * happened. The one case that still stops the close is a save that fails:
 * dropping the window then would destroy text with nowhere else to be.
 */
// Back should close the composer — with the same guard the close button uses,
// so a draft with unsaved content still gets its confirmation instead of
// vanishing on a swipe.
onBeforeUnmount(
  ui.registerOverlay({
    isOpen: () => composer.isOpen,
    dismiss: () => void requestCloseComposer(),
  }),
);

/**
 * Resolves `true` once the composer is gone, `false` when it had to stay.
 * `save` keeps content the form calls untouched but that is on no disk yet.
 */
function hasOnlyCopy(form: ComposeViewHandle | null): boolean {
  // A local ID is allocated before the first write confirms, even on failure.
  return holdsOnlyCopy(composer.request) && !form?.hasSavedDraft();
}

async function requestCloseComposer({ save = false }: { save?: boolean } = {}): Promise<boolean> {
  if (closeBusy.value) return false;
  closeBusy.value = true;
  popoutError.value = '';
  try {
    if (!save && !hasOnlyCopy(formRef.value) && !formRef.value?.shouldConfirmClose()) {
      await formRef.value?.closeWithoutSaving();
      composer.close();
      return true;
    }
    const savedDraftId = await formRef.value?.persistDraft({ silent: true });
    if (!savedDraftId && formRef.value?.draftConflict()) {
      // Sent or discarded elsewhere: saving again cannot succeed, and the X
      // must not turn into a wall. The form asks before letting go.
      if (!(await formRef.value.confirmLeaveAfterConflict())) return false;
      clearCloseFailure();
      composer.close();
      return true;
    }
    if (!savedDraftId) {
      // The window stays open on purpose — dropping it would take the text
      // with it. But the thin line under the title bar was the only sign, so
      // the X read as broken rather than as "your draft is not on disk".
      popoutError.value = t('compose.draft.saveFailedStaysOpen');
      clearCloseFailure();
      closeFailureToast = toast.error(t('compose.draft.saveFailedStaysOpen'), {
        action: {
          label: t('common.retry'),
          handler: () => void requestCloseComposer({ save }),
        },
      });
      return false;
    }
    clearCloseFailure();
    composer.close();
    toast.info(t('compose.draft.savedAsDraft'), {
      timeout: UNDO_TIMEOUT_MS,
      // The way back in, not a delete beside a success, under the draft card's
      // own name for it; the card and Drafts keep Discard where the draft is.
      action: { label: t('thread.draft.continueEditing'), handler: () => void composer.openDraft(savedDraftId) },
    });
    return true;
  } finally {
    closeBusy.value = false;
  }
}

/**
 * A second request (reply, mailto, tray, notification) while a composer is
 * open. Untouched composers make way; one with work in it asks first and is
 * then saved through the regular close path, which keeps it open if that fails.
 * That failure is `unsaved`, not `kept`: the user agreed to the replacement.
 * A question another dialog took away is `interrupted`: nobody answered it.
 */
async function confirmReplace(next: ComposerRequest): Promise<ComposerReplaceOutcome> {
  const form = formRef.value;
  // No form to save it from: content only the request holds stays.
  if (!form) return holdsOnlyCopy(composer.request) ? 'interrupted' : 'replaced';
  // The same draft is already in front of the user.
  if (next.draftId && next.draftId === form.currentDraftId()) return 'kept';
  // The form measures edits from what it opened with, so a notification reply
  // looks untouched, yet until its first save it exists nowhere else.
  if (closeBusy.value) return 'interrupted';
  const onlyCopy = hasOnlyCopy(form);
  if (!onlyCopy && !form.shouldConfirmClose()) {
    await form.closeWithoutSaving();
    return 'replaced';
  }
  const decision = await confirm.decide({
    title: t('compose.replace.title'),
    body: t('compose.replace.body'),
    confirmLabel: t('compose.replace.confirm'),
  });
  if (decision === 'preempted') return 'interrupted';
  if (decision === 'declined') return 'kept';
  return (await requestCloseComposer({ save: onlyCopy })) ? 'replaced' : 'unsaved';
}

onBeforeUnmount(composer.setReplaceGuard(confirmReplace));

function toggleMaximize() {
  maximized.value = !maximized.value;
  if (!maximized.value) {
    nextTick(() => {
      if (manuallyPlaced.value) fitIntoLayer();
      else placeInitially();
    });
  }
}

async function openInOwnWindow() {
  if (closeBusy.value) return;
  closeBusy.value = true;
  popoutError.value = '';
  try {
    // The standalone route only receives a draft ID, not reply context.
    const needsReplyContext = composer.request?.mode === 'reply' || composer.request?.mode === 'reply-all';
    const draftId = await formRef.value?.persistDraft({ silent: true, forWindowHandoff: needsReplyContext });
    if (!draftId && (needsReplyContext || hasOnlyCopy(formRef.value) || formRef.value?.shouldConfirmClose())) {
      popoutError.value = t('compose.draft.saveFailedStaysOpen');
      return;
    }
    await composeWindow.open(draftId ?? null);
    // The popout owns the draft now; a save from here would race its first edit.
    await formRef.value?.closeWithoutSaving();
    composer.close();
  } catch (error) {
    popoutError.value = t('compose.window.popOutFailed', {
      error: backendErrorLabel(error),
    });
  } finally {
    closeBusy.value = false;
  }
}

function finishComposer() {
  composer.close();
}

function onResize() {
  if (!maximized.value && composer.isOpen) {
    if (manuallyPlaced.value) fitIntoLayer();
    else placeInitially();
  }
}

watch(
  () => composer.instance,
  async () => {
    if (!composer.isOpen) return;
    popoutError.value = '';
    closeBusy.value = false;
    endWindowInteraction();
    maximized.value = false;
    await nextTick();
    manuallyPlaced.value = false;
    placeInitially();
  },
  // App mounts this host only after opening, so the initial request already
  // exists when setup runs. A non-immediate watcher never places that window.
  { immediate: true },
);

// A drag moves the send row by transform, which no layout event reports;
// a toast that is already up has to follow it.
watch([x, y, width, height, maximized], refreshToastClearance, { flush: 'post' });

let layerObserver: ResizeObserver | null = null;
// The pane also changes width when the list beside it is resized.
let observedDock: Element | null = null;
function observeDock() {
  const pane = dockPane();
  if (!layerObserver || pane === observedDock) return;
  if (observedDock) layerObserver.unobserve(observedDock);
  if (pane) layerObserver.observe(pane);
  observedDock = pane;
}
onMounted(() => {
  if (typeof ResizeObserver === 'undefined' || !layerRef.value) return;
  layerObserver = new ResizeObserver(onResize);
  layerObserver.observe(layerRef.value);
  observeDock();
});

if (typeof window !== 'undefined') window.addEventListener('resize', onResize);

onBeforeUnmount(() => {
  layerObserver?.disconnect();
  window.removeEventListener('resize', onResize);
  endWindowInteraction();
});
</script>

<template>
  <!-- `data-composer-surface` is the contract useKeyboard reads: clicks in here
       keep their focus, and global single-key shortcuts stay out. -->
  <div ref="layerRef" class="composer-layer" data-composer-surface aria-live="polite">
    <Transition name="composer-window">
      <section
        v-if="request"
        ref="windowRef"
        :key="composer.instance"
        :class="[
          'composer-window',
          {
            'composer-window--maximized': maximized || ui.isMobile,
            'composer-window--moving': dragging || resizing,
          },
        ]"
        :style="windowStyle"
        role="dialog"
        aria-modal="true"
        :aria-label="$t('compose.window.ariaLabel')"
        @keydown.tab="trap.onTab"
      >
        <header class="composer-chrome" @pointerdown="beginDrag" @dblclick="!ui.isMobile && toggleMaximize()">
          <!-- On a phone the composer fills the screen, so leaving it is going
               back, not closing a window. The X stays for the desktop, where it
               really is one. -->
          <IconButton
            v-if="ui.isMobile"
            class="composer-back"
            :aria-label="$t('common.back')"
            @click.stop="requestCloseComposer()"
           :title="$t('common.back')">
            <AppIcon :icon="ChevronLeft" size="lg" />
          </IconButton>
          <!-- The phone's bar trades the title for the sender, which is a
               choice, and puts Send where the thumb finds it with the
               keyboard up: the footer steps aside while the format bar rides
               on the keyboard. The dialog's label still names the screen. -->
          <div v-if="ui.isMobile" ref="chromeSlotRef" class="composer-chrome-slot" />
          <div v-else class="composer-heading">
            <strong>{{ composerHeading }}</strong>
          </div>
          <div v-if="!ui.isMobile" class="composer-window-actions">
            <IconButton
              :title="maximized ? $t('compose.window.restore') : $t('compose.window.maximize')"
              :aria-label="maximized ? $t('compose.window.restore') : $t('compose.window.maximize')"
              @click.stop="toggleMaximize"
            >
              <AppIcon v-if="!maximized" :icon="Maximize2" />
              <AppIcon v-else :icon="Minimize2" />
            </IconButton>
            <IconButton :title="$t('compose.window.popOut')" :aria-label="$t('compose.window.popOut')" @click.stop="openInOwnWindow">
              <AppIcon :icon="SquareArrowOutUpRight" />
            </IconButton>
            <IconButton :title="$t('compose.window.close')" :aria-label="$t('compose.window.close')" @click.stop="requestCloseComposer()">
              <AppIcon :icon="X" />
            </IconButton>
          </div>
        </header>

        <p v-if="popoutError" class="composer-error" role="alert">{{ popoutError }}</p>
        <ComposeView
          ref="formRef"
          embedded
          :inert="closeBusy"
          :mode="request.mode"
          :thread-id="request.threadId ?? null"
          :initial-draft-id="request.draftId ?? null"
          :initial-to="request.to ?? []"
          :initial-cc="request.cc ?? []"
          :initial-bcc="request.bcc ?? []"
          :initial-body-html="request.bodyHtml ?? null"
          :initial-subject="request.subject ?? ''"
          :initial-body="request.body ?? ''"
          :initial-attachments="request.attachments ?? []"
          :initial-content-unsaved="request.unsavedContent ?? false"
          :initial-source-id="request.sourceId ?? null"
          :initial-reply-to-message-id="request.replyToMessageId ?? null"
          @update:title="composer.setTitle"
          @update:mode="composer.adoptDraftMode"
          @stored="composer.markStored"
          @sent="finishComposer"
          @close="finishComposer"
        />

        <template v-if="!maximized && !ui.isMobile">
          <div
            v-for="direction in RESIZE_DIRECTIONS"
            :key="direction"
            aria-hidden="true"
            :class="['composer-resize-zone', `composer-resize-zone--${direction}`]"
            @pointerdown.stop="beginResize($event, direction)"
          />
        </template>
      </section>
    </Transition>
  </div>
</template>

<style scoped>
.composer-layer {
  position: absolute;
  inset: var(--toast-reserved-height, 0px) 0 0;
  z-index: 240;
  pointer-events: none;
  overflow: hidden;
}

.composer-window {
  position: absolute;
  top: 0;
  left: 0;
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  pointer-events: auto;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-lg);
  background: var(--bg-surface);
  box-shadow: var(--shadow-lg);
  backdrop-filter: blur(28px) saturate(125%);
  -webkit-backdrop-filter: blur(28px) saturate(125%);
  transition: transform var(--duration-spatial) var(--ease-out), width var(--duration-slow) var(--ease-out), height var(--duration-slow) var(--ease-out), inset var(--duration-slow) var(--ease-out), border-radius var(--duration-slow) var(--ease-out);
}

/* Full bleed on a phone, but not underneath the status bar or the gesture
   pill: inset: 0 puts the chrome under the clock and the send row under the
   navigation bar. */
.composer-window--maximized {
  padding:
    var(--satchel-safe-area-top)
    var(--satchel-safe-area-right)
    var(--satchel-safe-area-bottom)
    var(--satchel-safe-area-left);
}

.composer-back {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  height: 44px;
  margin-right: 2px;
  border: 0;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  background: transparent;
  cursor: pointer;
}

.composer-window > :deep(.compose) {
  flex: 1;
  min-height: 0;
}

.composer-window--moving {
  transition: none;
  user-select: none;
}

.composer-window--maximized {
  border-radius: var(--radius-md);
}

.composer-chrome {
  min-width: 0;
  height: 48px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 0 8px 0 22px;
  border-bottom: 1px solid var(--border-color-muted);
  cursor: grab;
  touch-action: none;
}

.composer-chrome:active { cursor: grabbing; }

/* On a phone the chrome is a navigation bar: Back, then what this screen is.
   Pushed to the far end, the title sat where an action belongs. */
.composer-window--maximized .composer-chrome:has(.composer-back) {
  justify-content: flex-start;
  gap: 4px;
  height: 52px;
  padding: 0 12px 0 4px;
  cursor: default;
}

.composer-window--maximized .composer-chrome:has(.composer-back) .composer-heading strong {
  font-size: var(--font-size-lg);
}

.composer-chrome-slot {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: var(--space-sm);
}

.composer-heading { min-width: 0; }

.composer-heading strong {
  display: block;
  min-width: 0;
  overflow: hidden;
  color: var(--text-primary);
  font-size: var(--font-size-md);
  font-weight: var(--weight-strong);
  letter-spacing: 0.01em;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.composer-window-actions {
  flex: none;
  display: flex;
  align-items: center;
  gap: 2px;
}

.composer-error {
  margin: 0;
  padding: 8px 18px;
  color: var(--accent-red);
  background: color-mix(in srgb, var(--accent-red) 9%, var(--bg-surface));
  font-size: var(--font-size-xs);
}

.composer-resize-zone {
  position: absolute;
  z-index: 5;
  touch-action: none;
}

.composer-resize-zone--n,
.composer-resize-zone--s {
  left: 12px;
  right: 12px;
  height: 7px;
  cursor: ns-resize;
}
.composer-resize-zone--n { top: 0; }
.composer-resize-zone--s { bottom: 0; }

.composer-resize-zone--e,
.composer-resize-zone--w {
  top: 12px;
  bottom: 12px;
  width: 7px;
  cursor: ew-resize;
}
.composer-resize-zone--e { right: 0; }
.composer-resize-zone--w { left: 0; }

.composer-resize-zone--ne,
.composer-resize-zone--se,
.composer-resize-zone--sw,
.composer-resize-zone--nw {
  width: 14px;
  height: 14px;
}
.composer-resize-zone--ne { top: 0; right: 0; cursor: nesw-resize; }
.composer-resize-zone--se { right: 0; bottom: 0; cursor: nwse-resize; }
.composer-resize-zone--sw { bottom: 0; left: 0; cursor: nesw-resize; }
.composer-resize-zone--nw { top: 0; left: 0; cursor: nwse-resize; }

.composer-window-enter-active,
.composer-window-leave-active {
  transition: opacity var(--duration-normal) var(--ease-out), transform var(--duration-slow) var(--ease-out);
}

.composer-window-enter-from,
.composer-window-leave-to {
  opacity: 0;
  transform: translate3d(v-bind('x + "px"'), calc(v-bind('y + "px"') + 24px), 0) scale(0.97) !important;
}

@media (max-width: 767px) {
  .composer-window {
    border: 0;
    border-radius: 0;
  }

  .composer-chrome {
    height: 52px;
    padding-left: 16px;
  }

  .composer-window-actions button:first-child { display: none; }
}

@media (prefers-reduced-motion: reduce) {
  .composer-window,
  .composer-window-enter-active,
  .composer-window-leave-active { transition: none; }
}
</style>
