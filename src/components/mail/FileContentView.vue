<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, ref, watch } from 'vue';
import type { ArchiveEntryPreviewKind } from '@/utils/attachmentPreview';

const PdfPreview = defineAsyncComponent(() => import('./PdfPreview.vue'));

/** Bytes Satchel can show itself: an attachment, or one file out of an archive. */
const props = defineProps<{
  bytes: Uint8Array;
  kind: ArchiveEntryPreviewKind;
  mime: string;
  name: string;
}>();

const objectUrl = ref('');
const pdfFailed = ref(false);

function releaseObjectUrl() {
  if (objectUrl.value) URL.revokeObjectURL(objectUrl.value);
  objectUrl.value = '';
}

watch(() => [props.bytes, props.kind, props.mime] as const, ([bytes, kind, mime]) => {
  releaseObjectUrl();
  pdfFailed.value = false;
  if (kind !== 'image') return;
  // `Uint8Array<ArrayBufferLike>` is not a `BlobPart`; the slice narrows it.
  const view = bytes.slice();
  objectUrl.value = URL.createObjectURL(new Blob([view.buffer as ArrayBuffer], { type: mime }));
}, { immediate: true });

onBeforeUnmount(releaseObjectUrl);

const decodedText = computed(() => {
  if (props.kind !== 'text') return '';
  try {
    return new TextDecoder().decode(props.bytes);
  } catch {
    return '';
  }
});
</script>

<template>
  <img v-if="kind === 'image'" class="file-content__image" :src="objectUrl" :alt="name" />
  <Suspense v-else-if="kind === 'pdf' && !pdfFailed">
    <PdfPreview :key="name" :bytes="bytes" @failed="pdfFailed = true" />
    <template #fallback>
      <div class="state" role="status">{{ $t('mail.attachment.loading') }}</div>
    </template>
  </Suspense>
  <div v-else-if="kind === 'pdf'" class="state error">
    <p>{{ $t('mail.attachment.pdfFailed') }}</p>
    <slot name="pdf-failed" />
  </div>
  <pre v-else class="file-content__text">{{ decodedText }}</pre>
</template>

<style scoped>
.file-content__image { max-width: 100%; max-height: 100%; object-fit: contain; }
.file-content__text {
  width: 100%; height: 100%; padding: 16px; margin: 0;
  font-family: var(--font-mono); font-size: var(--font-size-sm);
  color: var(--text-primary); overflow: auto; white-space: pre-wrap;
}
.state { color: var(--text-secondary); padding: 32px; text-align: center; }
.state.error { color: var(--accent-red); }
</style>
