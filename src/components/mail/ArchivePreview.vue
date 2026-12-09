<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { ChevronLeft, File as FileIcon, Lock, TriangleAlert } from 'lucide';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import ListRowButton from '@/components/ui/ListRowButton.vue';
import { useAttachmentActions } from '@/composables/useAttachmentActions';
import type { BackendArchiveEntry, BackendArchiveListing } from '@/types/messages';
import { archiveEntryPreviewKind, imageMimeForName, type ArchiveEntryPreviewKind } from '@/utils/attachmentPreview';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { formatBytes } from '@/utils/formatBytes';
import FileContentView from './FileContentView.vue';

const props = defineProps<{ attachmentId: string }>();

const actions = useAttachmentActions();

const listing = ref<BackendArchiveListing | null>(null);
const loading = ref(true);
const error = ref('');

interface OpenEntry {
  entry: BackendArchiveEntry;
  kind: ArchiveEntryPreviewKind;
  bytes: Uint8Array | null;
  error: string;
}
const opened = ref<OpenEntry | null>(null);
// `opened` holds a reactive copy, so a late answer is matched by number, not identity.
let entryRequest = 0;

let request: symbol | null = null;

watch(() => props.attachmentId, async (attachmentId) => {
  const token = Symbol(attachmentId);
  request = token;
  listing.value = null;
  closeEntry();
  error.value = '';
  loading.value = true;
  try {
    const result = await actions.listArchive(attachmentId);
    if (request === token) listing.value = result;
  } catch (err) {
    if (request === token) error.value = backendErrorLabel(err);
  } finally {
    if (request === token) loading.value = false;
  }
}, { immediate: true });

onBeforeUnmount(() => {
  request = null;
  entryRequest += 1;
});

// Paths already name their folders; directory entries would only repeat them.
const files = computed(() => listing.value?.entries.filter((entry) => !entry.is_dir) ?? []);
const unpackedSize = computed(() => files.value.reduce((sum, entry) => sum + entry.size, 0));
const hidden = computed(() => (listing.value ? listing.value.total_entries - listing.value.entries.length : 0));
const warnings = computed(() => files.value.filter((entry) => entry.executable).length);

function previewKind(entry: BackendArchiveEntry): ArchiveEntryPreviewKind | null {
  if (entry.encrypted) return null;
  if (listing.value && entry.size > listing.value.preview_limit_bytes) return null;
  return archiveEntryPreviewKind(entry.name);
}

function splitName(name: string): { folder: string; leaf: string } {
  const trimmed = name.replace(/\/$/, '');
  const slash = trimmed.lastIndexOf('/');
  return slash < 0
    ? { folder: '', leaf: trimmed }
    : { folder: trimmed.slice(0, slash + 1), leaf: trimmed.slice(slash + 1) };
}

async function openEntry(entry: BackendArchiveEntry) {
  const kind = previewKind(entry);
  if (!kind) return;
  const token = ++entryRequest;
  opened.value = { entry, kind, bytes: null, error: '' };
  try {
    const bytes = await actions.readArchiveEntry(props.attachmentId, entry.index);
    if (token === entryRequest && opened.value) opened.value = { ...opened.value, bytes };
  } catch (err) {
    if (token === entryRequest && opened.value) {
      opened.value = { ...opened.value, error: backendErrorLabel(err) };
    }
  }
}

function closeEntry() {
  entryRequest += 1;
  opened.value = null;
}
</script>

<template>
  <div class="archive">
    <div v-if="loading" class="archive__state" role="status">{{ $t('mail.attachment.loading') }}</div>
    <div v-else-if="error" class="archive__state archive__state--error">{{ error }}</div>

    <template v-else-if="opened">
      <div class="archive__bar">
        <AppButton variant="ghost" size="sm" @click="closeEntry">
          <AppIcon :icon="ChevronLeft" size="sm" />
          {{ $t('mail.attachment.archive.back') }}
        </AppButton>
        <span class="archive__path">{{ opened.entry.name }}</span>
      </div>
      <div class="archive__content">
        <div v-if="opened.error" class="archive__state archive__state--error">{{ opened.error }}</div>
        <FileContentView
          v-else-if="opened.bytes"
          :bytes="opened.bytes"
          :kind="opened.kind"
          :mime="opened.kind === 'image' ? imageMimeForName(opened.entry.name) : ''"
          :name="opened.entry.name"
        />
        <div v-else class="archive__state" role="status">{{ $t('mail.attachment.loading') }}</div>
      </div>
    </template>

    <template v-else-if="listing">
      <div class="archive__bar archive__summary">
        <span>{{ $t('mail.attachment.archive.summary', { count: files.length, size: formatBytes(unpackedSize) }, files.length) }}</span>
        <span v-if="warnings" class="archive__warning">
          <AppIcon :icon="TriangleAlert" size="sm" />
          {{ $t('mail.attachment.archive.programs', { count: warnings }, warnings) }}
        </span>
      </div>
      <ul class="archive__list">
        <li v-for="entry in files" :key="entry.index">
          <ListRowButton
            class="archive__row"
            :disabled="!previewKind(entry)"
            :title="previewKind(entry) ? $t('mail.attachment.archive.open', { name: entry.name }) : undefined"
            @click="openEntry(entry)"
          >
            <AppIcon class="archive__icon" :icon="FileIcon" size="sm" />
            <span class="archive__name">
              <span class="archive__folder">{{ splitName(entry.name).folder }}</span>{{ splitName(entry.name).leaf }}
            </span>
            <span v-if="entry.encrypted" class="archive__flag" :title="$t('mail.attachment.archive.encrypted')">
              <AppIcon :icon="Lock" size="sm" />
            </span>
            <span
              v-if="entry.executable"
              class="archive__flag archive__flag--danger"
              :title="entry.double_extension ? $t('mail.attachment.archive.disguised') : $t('mail.attachment.archive.program')"
            >
              <AppIcon :icon="TriangleAlert" size="sm" />
            </span>
            <span class="archive__size">{{ formatBytes(entry.size) }}</span>
          </ListRowButton>
        </li>
      </ul>
      <p v-if="hidden > 0" class="archive__more">
        {{ $t('mail.attachment.archive.more', { count: hidden }, hidden) }}
      </p>
    </template>
  </div>
</template>

<style scoped>
.archive {
  align-self: stretch;
  width: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
}
.archive__bar {
  display: flex;
  align-items: center;
  gap: var(--space-md);
  padding: var(--space-sm) var(--space-lg);
  border-bottom: 1px solid var(--border-color-muted);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}
.archive__summary { justify-content: space-between; }
.archive__path {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-primary);
}
.archive__warning {
  display: inline-flex;
  align-items: center;
  gap: var(--space-xs);
  color: var(--accent-red);
}
.archive__content {
  flex: 1;
  min-height: 0;
  overflow: auto;
  display: flex;
  align-items: center;
  justify-content: center;
}
.archive__list {
  flex: 1;
  min-height: 0;
  overflow: auto;
  margin: 0;
  padding: var(--space-xs) var(--space-sm);
  list-style: none;
}
.archive__row {
  display: flex;
  align-items: center;
  gap: var(--space-sm);
  padding: var(--space-1-5) var(--space-sm);
  font-size: var(--font-size-sm);
}
.archive__row:disabled { color: var(--text-secondary); }
.archive__icon { flex-shrink: 0; color: var(--text-tertiary); }
.archive__name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.archive__folder { color: var(--text-tertiary); }
.archive__flag { display: inline-flex; flex-shrink: 0; color: var(--text-tertiary); }
.archive__flag--danger { color: var(--accent-red); }
.archive__size {
  flex-shrink: 0;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}
.archive__more {
  margin: 0;
  padding: var(--space-sm) var(--space-lg);
  color: var(--text-tertiary);
  font-size: var(--font-size-sm);
}
.archive__state { padding: var(--space-2xl); text-align: center; color: var(--text-secondary); }
.archive__state--error { color: var(--accent-red); }
</style>
