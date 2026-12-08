<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { writeClipboardText } from '@/services/clipboard';
import { useI18n } from 'vue-i18n';
import { useConfirm } from '@/composables/useConfirm';
import {
  backendErrorKey,
  backendChooseSavePath,
  backendDeletePgpKey,
  backendExportPgpPublicKey,
  backendListAccounts,
  backendListAliases,
  backendListDefaultPgpKeys,
  backendSetDefaultPgpKey,
  backendGeneratePgpKey,
  backendImportPgpKeys,
  backendListPgpKeys,
  backendPgpEngineStatus,
  backendUnlockPgpKeys,
  backendValidatePgpBundlePassphrase,
  translateBackendError,
  type BackendGeneratePgpKeyResult,
  type BackendPgpEngineStatus,
  type BackendPgpKey,
} from '@/services/backend';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import { useToast } from '@/composables/useToast';
import AppButton from '@/components/ui/AppButton.vue';
import { useMessagesStore } from '@/stores/messages';
import { usePgpStore } from '@/stores/pgp';
import { canSignFor, normalizeMailbox } from '@/utils/pgpIdentity';

const { t } = useI18n();
const { ask } = useConfirm();
const toast = useToast();
const messages = useMessagesStore();
const pgpStore = usePgpStore();

const loadingKeys = ref(false);
const defaults = ref<Record<string, string>>({});
/** The saved preferences could not be read; the selectors stay locked until they can. */
const defaultsFailed = ref(false);
const addresses = ref<string[]>([]);
const importingBundle = ref(false);
const generatingKey = ref(false);
const deletingKeyId = ref<string | null>(null);
const unlockingKeyId = ref<string | null>(null);
const dragActive = ref(false);
const dragDepth = ref(0);


const keys = ref<BackendPgpKey[]>([]);
const engineStatus = ref<BackendPgpEngineStatus | null>(null);
const statusText = ref('');
const fileInput = ref<HTMLInputElement | null>(null);

const importLabelPrefix = ref('');
const importPassphrase = ref('');
const importArmored = ref('');

const generateName = ref('');
const generateEmail = ref('');
const generateLabel = ref('');
const generatePassphrase = ref('');
const generatedPublicKey = ref('');
const generatedFingerprint = ref('');
const pendingImportFileName = ref('');
const importValidationText = ref('');
const importValidationTone = ref<'ok' | 'warn' | 'error' | ''>('');
const validatingImportPassphrase = ref(false);
const showImportArmored = ref(false);
const unlockEditorKeyId = ref<string | null>(null);
const unlockPassphrase = ref('');
let importValidationTimer: ReturnType<typeof setTimeout> | null = null;

function formatFingerprint(raw: string): string {
  const compact = raw.replace(/\s+/g, '').toUpperCase();
  return compact.replace(/(.{4})/g, '$1 ').trim();
}

const unlockingInProgress = computed(() => unlockingKeyId.value !== null);

async function loadKeys() {
  loadingKeys.value = true;
  try {
    keys.value = await backendListPgpKeys();
  } catch (error) {
    keys.value = [];
    statusText.value = t('settings.pgp.keysLoadFailed', {
      error: backendErrorLabel(error),
    });
  } finally {
    loadingKeys.value = false;
  }
}

async function loadDefaults() {
  try {
    const [rows, accounts, aliases] = await Promise.all([
      backendListDefaultPgpKeys(),
      backendListAccounts(),
      backendListAliases(),
    ]);
    defaults.value = Object.fromEntries(rows.map((row) => [normalizeMailbox(row.address), row.key_id]));
    const own = [
      ...accounts.filter((account) => account.kind === 'email').map((account) => account.email),
      ...aliases.map((alias) => alias.email),
    ].map((address) => normalizeMailbox(address)).filter(Boolean);
    addresses.value = [...new Set(own)];
    defaultsFailed.value = false;
  } catch {
    defaultsFailed.value = true;
  }
}

/** Reads everything the pane shows again, including what failed before. */
async function refresh() {
  await Promise.all([loadKeys(), loadDefaults(), pgpStore.load()]);
}

/** Private keys that may sign for the address, judged like the signature verifier does. */
function keysFor(address: string): BackendPgpKey[] {
  return keys.value.filter((key) => canSignFor(key, address));
}

const identitiesWithKeys = computed(() => addresses.value.filter((address) => keysFor(address).length > 0));

async function setDefault(address: string, event: Event) {
  const keyId = (event.target as HTMLSelectElement).value || null;
  try {
    await backendSetDefaultPgpKey(address, keyId);
    statusText.value = t('settings.pgp.defaultKeySaved', { address });
  } catch (error) {
    toast.error(t('settings.pgp.defaultKeyFailed', { error: backendErrorLabel(error) }));
  }
  await loadDefaults();
  void pgpStore.load();
}

async function copyKeyPublic(key: BackendPgpKey) {
  try {
    await writeClipboardText(await backendExportPgpPublicKey(key.id));
    statusText.value = t('settings.pgp.publicKeyCopied');
  } catch (error) {
    toast.error(t('settings.pgp.publicKeyExportFailed', { error: backendErrorLabel(error) }));
  }
}

async function savePublicKey(key: BackendPgpKey) {
  try {
    const path = await backendChooseSavePath({
      suggestedName: `${key.fingerprint.replace(/\s+/g, '').slice(-16)}.asc`,
      filterName: t('settings.pgp.publicKeyFileType'),
      extensions: ['asc'],
    });
    if (!path) return;
    await backendExportPgpPublicKey(key.id, path);
    statusText.value = t('settings.pgp.publicKeySaved');
  } catch (error) {
    toast.error(t('settings.pgp.publicKeyExportFailed', { error: backendErrorLabel(error) }));
  }
}

function resetImportFields() {
  importArmored.value = '';
  importLabelPrefix.value = '';
  pendingImportFileName.value = '';
  importPassphrase.value = '';
  importValidationText.value = '';
  importValidationTone.value = '';
  showImportArmored.value = false;
}

function setImportValidation(tone: 'ok' | 'warn' | 'error' | '', text: string) {
  importValidationTone.value = tone;
  importValidationText.value = text;
}

function inferLabelPrefix(fileName: string): string | undefined {
  const trimmed = fileName.trim();
  if (!trimmed) return undefined;
  const base = trimmed.replace(/\.[^.]+$/, '').trim();
  return base || undefined;
}

async function verifyImportPassphrase(auto = false): Promise<boolean> {
  const armoredBundle = importArmored.value.trim();
  if (!armoredBundle) {
    if (!auto) {
      setImportValidation('error', t('settings.pgp.addMaterialFirst'));
    }
    return false;
  }

  const passphrase = importPassphrase.value.trim();
  if (!passphrase) {
    if (!auto) {
      setImportValidation('', t('settings.pgp.noPassphraseSet'));
    }
    return true;
  }

  validatingImportPassphrase.value = true;
  try {
    const result = await backendValidatePgpBundlePassphrase({
      armoredBundle,
      passphrase,
    });

    if (result.private_keys === 0) {
      setImportValidation('warn', t('settings.pgp.noPrivateKeysInBundle'));
      return true;
    }

    if (result.matching_keys === 0) {
      setImportValidation(
        'error',
        t('settings.pgp.passphraseMismatch', { total: result.private_keys }),
      );
      return false;
    }

    if (result.failing_keys > 0) {
      setImportValidation(
        'warn',
        t('settings.pgp.passphrasePartial', {
          matching: result.matching_keys,
          total: result.private_keys,
        }),
      );
      return true;
    }

    setImportValidation('ok', t('settings.pgp.passphraseVerified', result.matching_keys));
    return true;
  } catch (error) {
    const message = backendErrorLabel(error);
    setImportValidation('error', t('settings.pgp.passphraseCheckFailed', { error: message }));
    return false;
  } finally {
    validatingImportPassphrase.value = false;
  }
}

async function importBundle(rawBundle: string, labelPrefix?: string) {
  const armoredBundle = rawBundle.trim();
  if (!armoredBundle) {
    statusText.value = t('settings.pgp.noKeyMaterial');
    return;
  }

  importingBundle.value = true;
  statusText.value = '';
  try {
    const result = await backendImportPgpKeys({
      armoredBundle,
      labelPrefix: labelPrefix || importLabelPrefix.value || undefined,
      passphrase: importPassphrase.value || undefined,
    });
    await loadKeys();

    const summary = t('settings.pgp.importSummary', {
      imported: result.imported.length,
      detected: result.detected,
      skipped: result.skipped,
      failed: result.failed,
    });
    const failureDetails = result.failures
      .slice(0, 3)
      .map((failure) =>
        t('settings.pgp.importFailureDetail', {
          index: failure.index,
          reason: translateBackendError(failure.key) ?? t('backend.errors.unexpected'),
        }),
      )
      .join(' ');
    statusText.value = failureDetails ? `${summary} ${failureDetails}` : summary;

    if (result.imported.length > 0) {
      resetImportFields();
      await messages.reloadPgpMessages();
    }
  } catch (error) {
    statusText.value = t('settings.pgp.importFailed', {
      error: backendErrorLabel(error),
    });
  } finally {
    importingBundle.value = false;
  }
}

async function importFromTextarea() {
  const canProceed = await verifyImportPassphrase(false);
  if (!canProceed) {
    statusText.value = t('settings.pgp.importStopped');
    return;
  }
  await importBundle(importArmored.value);
}

function openFilePicker() {
  fileInput.value?.click();
}

async function stageImportFromFile(file: File) {
  const text = await file.text();
  importArmored.value = text;
  showImportArmored.value = false;
  pendingImportFileName.value = file.name;
  if (!importLabelPrefix.value.trim()) {
    importLabelPrefix.value = inferLabelPrefix(file.name) ?? '';
  }
  statusText.value = t('settings.pgp.fileLoaded', { name: file.name });
  if (importPassphrase.value.trim()) {
    void verifyImportPassphrase(true);
  }
}

async function onFilePicked(event: Event) {
  const target = event.target as HTMLInputElement;
  const file = target.files?.[0];
  if (!file) return;
  await stageImportFromFile(file);
  target.value = '';
}

function onDragOver(event: DragEvent) {
  event.preventDefault();
  dragActive.value = true;
  if (event.dataTransfer) {
    event.dataTransfer.dropEffect = 'copy';
  }
}

function onDragEnter(event: DragEvent) {
  event.preventDefault();
  dragDepth.value += 1;
  dragActive.value = true;
}

function onDragLeave(event: DragEvent) {
  event.preventDefault();
  dragDepth.value = Math.max(0, dragDepth.value - 1);
  if (dragDepth.value === 0) {
    dragActive.value = false;
  }
}

async function onDrop(event: DragEvent) {
  event.preventDefault();
  dragActive.value = false;
  dragDepth.value = 0;

  const itemFile =
    event.dataTransfer?.items &&
    Array.from(event.dataTransfer.items)
      .find((item) => item.kind === 'file')
      ?.getAsFile();
  const file = itemFile ?? event.dataTransfer?.files?.[0];
  if (file) {
    await stageImportFromFile(file);
    return;
  }

  const rawText = event.dataTransfer?.getData('text/plain') ?? '';
  if (rawText.trim()) {
    await importBundle(rawText);
  }
}

function clearImportMaterial() {
  importArmored.value = '';
  pendingImportFileName.value = '';
  setImportValidation('', '');
}

async function generateKey() {
  if (!generateName.value.trim() || !generateEmail.value.trim()) {
    statusText.value = t('settings.pgp.nameAndEmailRequired');
    return;
  }

  generatingKey.value = true;
  statusText.value = '';
  try {
    const generated: BackendGeneratePgpKeyResult = await backendGeneratePgpKey({
      name: generateName.value.trim(),
      email: generateEmail.value.trim(),
      label: generateLabel.value || undefined,
      passphrase: generatePassphrase.value || undefined,
    });
    await loadKeys();
    generatedPublicKey.value = generated.public_key.trim();
    generatedFingerprint.value = generated.fingerprint;
    statusText.value = t('settings.pgp.keyGenerated', { fingerprint: generated.fingerprint });
  } catch (error) {
    statusText.value = t('settings.pgp.keyGenerationFailed', {
      error: backendErrorLabel(error),
    });
  } finally {
    generatingKey.value = false;
  }
}

async function copyPublicKey() {
  if (!generatedPublicKey.value) return;
  try {
    await writeClipboardText(generatedPublicKey.value);
    statusText.value = t('settings.pgp.publicKeyCopied');
  } catch {
    statusText.value = t('settings.pgp.publicKeyCopyFailed');
  }
}

async function removeKey(key: BackendPgpKey) {
  // Deleting a private key is final: every mail ever encrypted for it stays
  // shut. The fingerprint is in the question so it is clear which one goes.
  const fingerprint = formatFingerprint(key.fingerprint);
  const question = key.key_type === 'private'
    ? t('settings.pgp.keyDeleteConfirmPrivate', { fingerprint })
    : t('settings.pgp.keyDeleteConfirmPublic', { fingerprint });
  const confirmed = await ask({
    title: t('settings.pgp.keyDeleteTitle'),
    body: question,
    confirmLabel: t('common.delete'),
    tone: 'danger',
  });
  if (!confirmed) return;

  deletingKeyId.value = key.id;
  statusText.value = '';
  try {
    await backendDeletePgpKey(key.id);
    await loadKeys();
    await loadDefaults();
    statusText.value = t('settings.pgp.keyDeleted', { fingerprint: key.fingerprint });
  } catch (error) {
    const message = t('settings.pgp.keyDeleteFailed', { error: backendErrorLabel(error) });
    statusText.value = message;
    // The grey status line reads like "Draft saved"; a failure needs its own voice.
    toast.error(message);
  } finally {
    deletingKeyId.value = null;
  }
}

async function unlockSingleKey(key: BackendPgpKey, passphrase?: string): Promise<boolean> {
  if (unlockingKeyId.value) {
    return false;
  }

  unlockingKeyId.value = key.id;
  statusText.value = t('settings.pgp.unlockInProgress');
  try {
    const result = await backendUnlockPgpKeys({
      keyId: key.id,
      passphrase: passphrase?.trim() || undefined,
    });
    if (result.key_ids.length > 0) {
      const unlockedSet = new Set(result.key_ids);
      keys.value = keys.value.map((candidate) =>
        unlockedSet.has(candidate.id)
          ? { ...candidate, is_unlocked: true }
          : candidate,
      );
    }
    void loadKeys();
    void pgpStore.load();
    await messages.reloadPgpMessages();
    statusText.value = t('settings.pgp.unlockSuccess', result.unlocked);
    unlockEditorKeyId.value = null;
    unlockPassphrase.value = '';
    return true;
  } catch (error) {
    const message = backendErrorLabel(error);
    statusText.value = t('settings.pgp.unlockFailed', { error: message });
    // The automatic attempt (empty or stored passphrase) was rejected: ask for one.
    if (!passphrase && backendErrorKey(error) === 'backend.errors.pgpStoredPassphraseRejected') {
      unlockEditorKeyId.value = key.id;
      statusText.value = key.has_passphrase
        ? t('settings.pgp.storedPassphraseFailed')
        : t('settings.pgp.passphraseRequired');
    }
    return false;
  } finally {
    unlockingKeyId.value = null;
  }
}

async function onUnlockClick(key: BackendPgpKey) {
  if (unlockEditorKeyId.value === key.id) {
    await submitUnlockPassphrase(key);
    return;
  }

  if (key.key_type !== 'private') {
    statusText.value = t('settings.pgp.unlockPrivateOnly');
    return;
  }

  await unlockSingleKey(key);
}

async function submitUnlockPassphrase(key: BackendPgpKey) {
  const candidate = unlockPassphrase.value.trim();
  if (!candidate) {
    statusText.value = t('settings.pgp.enterPassphrase');
    return;
  }
  await unlockSingleKey(key, candidate);
}

function cancelUnlockEditor() {
  unlockEditorKeyId.value = null;
  unlockPassphrase.value = '';
}

watch([importArmored, importPassphrase], () => {
  if (importValidationTimer) {
    clearTimeout(importValidationTimer);
    importValidationTimer = null;
  }

  setImportValidation('', '');
  if (!importArmored.value.trim() || !importPassphrase.value.trim()) {
    return;
  }

  importValidationTimer = setTimeout(() => {
    void verifyImportPassphrase(true);
  }, 450);
});

onBeforeUnmount(() => {
  if (importValidationTimer) {
    clearTimeout(importValidationTimer);
    importValidationTimer = null;
  }
});

onMounted(() => {
  void Promise.all([
    loadKeys().then(loadDefaults),
    backendPgpEngineStatus()
      .then((status) => {
        engineStatus.value = status;
      })
      .catch(() => {
        engineStatus.value = null;
      }),
  ]);
});
</script>

<template>
  <div class="section">
    <header class="section-header">
      <h3 class="settings-page-title">{{ $t('settings.sections.pgp.label') }}</h3>
      <p class="section-desc">{{ $t('settings.pgp.description') }}</p>
    </header>

    <p v-if="engineStatus && !engineStatus.available" class="pgp-engine-warning" role="alert">
      <strong>{{ $t('settings.pgp.engineUnavailableTitle') }}</strong>
      {{ $t('settings.pgp.engineUnavailableBody') }}
    </p>

    <section class="keys">
      <header class="keys-header">
        <h4>{{ $t('settings.pgp.storedKeysTitle') }}</h4>
        <AppButton :disabled="loadingKeys || importingBundle" @click="refresh">
          {{ loadingKeys ? $t('common.loading') : $t('common.refresh') }}
        </AppButton>
      </header>

      <p v-if="loadingKeys" class="empty">{{ $t('settings.pgp.keysLoading') }}</p>
      <p v-else-if="keys.length === 0" class="empty">{{ $t('settings.pgp.keysEmpty') }}</p>

      <div v-else class="key-list">
        <article
          v-for="key in keys"
          :key="key.id"
          class="key-card"
          :class="{ expanded: unlockEditorKeyId === key.id }"
        >
          <div class="key-row">
            <div class="key-info">
              <span class="key-label">
                {{ key.label }}
                <small v-if="key.is_unlocked" class="unlocked-pill">{{ $t('settings.pgp.unlockedPill') }}</small>
              </span>
              <span class="key-meta">{{ key.key_type === 'private' ? $t('settings.pgp.keyTypePrivate') : $t('settings.pgp.keyTypePublic') }}</span>
              <small
                v-if="key.key_type === 'private'"
                class="security-pill"
                :class="{ ok: key.has_passphrase, warn: !key.has_passphrase }"
              >
                {{ key.has_passphrase ? $t('settings.pgp.passphraseStored') : $t('settings.pgp.noPassphraseStored') }}
              </small>
              <span class="key-fingerprint">{{ formatFingerprint(key.fingerprint) }}</span>
            </div>
            <div class="key-card-actions">
              <AppButton size="sm" @click="copyKeyPublic(key)">{{ $t('settings.pgp.copyPublicKey') }}</AppButton>
              <AppButton size="sm" @click="savePublicKey(key)">{{ $t('settings.pgp.savePublicKey') }}</AppButton>
              <AppButton
                v-if="key.key_type === 'private' && !key.is_unlocked"
                size="sm"
                :disabled="unlockingKeyId !== null"
                @click="onUnlockClick(key)"
              >
                <template v-if="unlockingKeyId === key.id" #icon>
                  <span class="btn-spinner" aria-hidden="true" />
                </template>
                {{ unlockingKeyId === key.id ? $t('settings.pgp.unlocking') : unlockEditorKeyId === key.id ? $t('settings.pgp.unlockNow') : $t('settings.pgp.unlock') }}
              </AppButton>
              <AppButton
                variant="danger"
                size="sm"
                :disabled="deletingKeyId === key.id"
                @click="removeKey(key)"
              >
                {{ deletingKeyId === key.id ? $t('settings.pgp.deleting') : $t('common.delete') }}
              </AppButton>
            </div>
          </div>
          <div v-if="key.key_type === 'private' && unlockEditorKeyId === key.id" class="unlock-editor">
            <input
              v-model="unlockPassphrase"
              type="password"
              :placeholder="$t('settings.pgp.unlockPassphrasePlaceholder')"
              @keydown.enter.prevent="submitUnlockPassphrase(key)"
            />
            <AppButton
              :disabled="unlockingKeyId !== null || !unlockPassphrase.trim()"
              @click="submitUnlockPassphrase(key)"
            >
              <template v-if="unlockingKeyId === key.id" #icon>
                <span class="btn-spinner" aria-hidden="true" />
              </template>
              {{ $t('settings.pgp.unlock') }}
            </AppButton>
            <AppButton variant="ghost" :disabled="unlockingKeyId === key.id" @click="cancelUnlockEditor">
              {{ $t('common.cancel') }}
            </AppButton>
          </div>
        </article>
      </div>
    </section>


    <section v-if="identitiesWithKeys.length > 0 || defaultsFailed" class="keys">
      <header class="keys-header">
        <h4>{{ $t('settings.pgp.defaultKeysTitle') }}</h4>
      </header>
      <p class="keys-desc">{{ $t('settings.pgp.defaultKeysDescription') }}</p>
      <p v-if="defaultsFailed" class="pgp-engine-warning" role="alert">{{ $t('settings.pgp.defaultKeysLoadFailed') }}</p>
      <div v-else class="setting-group">
        <div v-for="address in identitiesWithKeys" :key="address" class="setting-row default-key-row">
          <span class="setting-label">{{ address }}</span>
          <select
            :aria-label="$t('settings.pgp.defaultKeyFor', { address })"
            :value="defaults[address] ?? ''"
            @change="setDefault(address, $event)"
          >
            <option value="">{{ $t('settings.pgp.defaultKeyAutomatic') }}</option>
            <option v-for="key in keysFor(address)" :key="key.id" :value="key.id">{{ key.label }}</option>
          </select>
        </div>
      </div>
    </section>

    <details class="keys pgp-key-task" :open="keys.length === 0">
      <summary>{{ $t('settings.pgp.importKeys') }}</summary>
      <div class="pgp-key-task-body">

        <div
          class="dropzone"
          :class="{ active: dragActive, loaded: !!pendingImportFileName }"
          @dragenter="onDragEnter"
          @dragover="onDragOver"
          @dragleave="onDragLeave"
          @drop="onDrop"
        >
          <p v-if="dragActive" class="dropzone-title">
            {{ $t('settings.pgp.dropRelease') }}
          </p>
          <p v-else-if="pendingImportFileName" class="dropzone-title">
            {{ $t('settings.pgp.dropLoaded', { name: pendingImportFileName }) }}
          </p>
          <p v-else class="dropzone-title">
            {{ $t('settings.pgp.dropHint') }}
          </p>
          <AppButton @click="openFilePicker">{{ $t('settings.pgp.chooseFile') }}</AppButton>
          <input
            ref="fileInput"
            class="hidden-input"
            type="file"
            accept=".asc,.txt,text/plain,application/pgp-keys"
            @change="onFilePicked"
          />
        </div>

        <div class="field-grid">
          <label class="field">
            <span class="field-label">{{ $t('settings.pgp.labelPrefix') }}</span>
            <input v-model="importLabelPrefix" :placeholder="$t('settings.pgp.labelPrefixPlaceholder')" />
          </label>
          <label class="field">
            <span class="field-label">{{ $t('settings.pgp.passphraseOptional') }}</span>
            <input v-model="importPassphrase" type="password" :placeholder="$t('settings.pgp.importPassphrasePlaceholder')" />
          </label>
        </div>

        <label class="field">
          <span class="field-label">{{ $t('settings.pgp.keyMaterial') }}</span>
          <div class="secure-material">
            <p v-if="importArmored.trim()" class="secure-material-info">
              {{ $t('settings.pgp.keyMaterialLoaded') }}
            </p>
            <p v-else class="secure-material-info">
              {{ $t('settings.pgp.keyMaterialEmpty') }}
            </p>
            <div class="secure-material-actions">
              <AppButton @click="showImportArmored = !showImportArmored">
                {{ showImportArmored ? $t('settings.pgp.hideManualInput') : $t('settings.pgp.pasteManually') }}
              </AppButton>
              <AppButton v-if="importArmored.trim()" variant="ghost" @click="clearImportMaterial">
                {{ $t('settings.pgp.clearMaterial') }}
              </AppButton>
            </div>
          </div>
          <textarea
            v-if="showImportArmored"
            v-model="importArmored"
            rows="7"
            :placeholder="$t('settings.pgp.keyMaterialPlaceholder')"
            autocomplete="off"
            autocorrect="off"
            autocapitalize="off"
            spellcheck="false"
          />
        </label>

        <div class="key-actions">
          <AppButton
            :disabled="validatingImportPassphrase || importingBundle"
            @click="verifyImportPassphrase(false)"
          >
            {{ validatingImportPassphrase ? $t('settings.pgp.checking') : $t('settings.pgp.verifyPassphrase') }}
          </AppButton>
          <AppButton variant="primary" :disabled="importingBundle" @click="importFromTextarea">
            {{ importingBundle ? $t('settings.pgp.importing') : $t('settings.pgp.importKeys') }}
          </AppButton>
        </div>
        <p v-if="importValidationText" class="inline-status" :class="importValidationTone">
          {{ importValidationText }}
        </p>
      </div>
    </details>

    <details class="keys pgp-key-task">
      <summary>{{ $t('settings.pgp.generateTitle') }}</summary>
      <div class="pgp-key-task-body">
        <p class="keys-desc">{{ $t('settings.pgp.generateDescription') }}</p>

        <div class="field-grid">
          <label class="field">
            <span class="field-label">{{ $t('common.name') }}</span>
            <input v-model="generateName" :placeholder="$t('settings.pgp.generateNamePlaceholder')" />
          </label>
          <label class="field">
            <span class="field-label">{{ $t('common.email') }}</span>
            <input v-model="generateEmail" type="email" :placeholder="$t('settings.pgp.generateEmailPlaceholder')" />
          </label>
        </div>

        <div class="field-grid">
          <label class="field">
            <span class="field-label">{{ $t('settings.pgp.labelOptional') }}</span>
            <input v-model="generateLabel" :placeholder="$t('settings.pgp.generateLabelPlaceholder')" />
          </label>
          <label class="field">
            <span class="field-label">{{ $t('settings.pgp.passphraseOptional') }}</span>
            <input v-model="generatePassphrase" type="password" :placeholder="$t('settings.pgp.generatePassphrasePlaceholder')" />
          </label>
        </div>

        <div class="key-actions">
          <AppButton variant="primary" :disabled="generatingKey" @click="generateKey">
            {{ generatingKey ? $t('settings.pgp.generating') : $t('settings.pgp.generateTitle') }}
          </AppButton>
        </div>

        <label v-if="generatedPublicKey" class="field">
          <span class="field-label">{{ generatedFingerprint
            ? $t('settings.pgp.generatedPublicKeyWithFingerprint', { fingerprint: generatedFingerprint })
            : $t('settings.pgp.generatedPublicKey') }}</span>
          <textarea :value="generatedPublicKey" rows="6" readonly />
          <div class="key-actions">
            <AppButton @click="copyPublicKey">{{ $t('settings.pgp.copyPublicKey') }}</AppButton>
          </div>
        </label>
      </div>
    </details>

    <p v-if="unlockingInProgress" class="status status-progress">{{ $t('settings.pgp.unlockingStatus') }}</p>
    <p v-if="statusText" class="status">{{ statusText }}</p>
  </div>
</template>

<style scoped>
.pgp-engine-warning {
  margin: 0 0 var(--space-md);
  padding: var(--space-2-5) var(--space-md);
  border: 1px solid color-mix(in srgb, var(--accent-amber) 45%, transparent);
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--accent-amber) 10%, transparent);
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  line-height: 1.5;
}

.section {
  display: grid;
  min-width: 0;
  gap: var(--space-5);
}

.section-header h3 {
  margin: 0;
  font-size: var(--font-size-2xl);
  font-weight: var(--weight-bold);
  letter-spacing: -0.02em;
  color: var(--text-primary);
}

.section-desc {
  margin: var(--space-xs) 0 0;
  font-size: var(--font-size-sm);
  color: var(--text-tertiary);
}

.keys {
  display: grid;
  min-width: 0;
  gap: var(--space-2-5);
  padding: var(--space-md);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--bg-base) 75%, transparent);
}

.pgp-key-task {
  display: block;
}

.pgp-key-task summary {
  cursor: pointer;
  color: var(--text-primary);
  font-size: var(--font-size-md);
  font-weight: var(--weight-semibold);
}

.pgp-key-task-body {
  display: grid;
  gap: var(--space-md);
  padding-top: var(--space-md);
}

.keys-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-md);
}

.keys-header h4 {
  margin: 0;
  font-size: var(--font-size-md);
  color: var(--text-primary);
}

.keys-desc {
  margin: 0;
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
}

.dropzone {
  border: 1px dashed var(--border-color);
  border-radius: var(--radius-sm);
  padding: var(--space-3-5);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-md);
  background: color-mix(in srgb, var(--bg-overlay) 45%, transparent);
  transition:
    border-color var(--duration-fast) var(--ease-out),
    background var(--duration-fast) var(--ease-out),
    box-shadow var(--duration-fast) var(--ease-out),
    transform var(--duration-fast) var(--ease-out);
}

.dropzone.active {
  border-color: var(--accent-primary);
  background: color-mix(in srgb, var(--accent-primary) 20%, var(--bg-overlay));
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--accent-primary) 45%, transparent);
  transform: translateY(-1px);
}

.dropzone.loaded {
  border-color: color-mix(in srgb, var(--accent-green) 40%, var(--border-color));
}

.dropzone-title {
  margin: 0;
  color: var(--text-primary);
  font-weight: var(--weight-semibold);
  font-size: var(--font-size-sm);
}

.hidden-input {
  display: none;
}

.field-grid {
  display: grid;
  gap: var(--space-2-5);
  grid-template-columns: repeat(2, minmax(0, 1fr));
}

.field {
  display: flex;
  flex-direction: column;
  gap: var(--space-1-5);
  min-width: 0;
}

.field-label {
  font-size: var(--font-size-xs);
  color: var(--text-tertiary);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.field input,
.field textarea {
  display: block;
  width: 100%;
  min-width: 0;
  appearance: none;
  -webkit-appearance: none;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-base);
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  padding: var(--space-sm) var(--space-2-5);
  font-family: var(--font-sans);
}

.field textarea {
  resize: vertical;
  min-height: 120px;
  font-family: var(--font-mono);
}

.secure-material {
  display: grid;
  gap: var(--space-sm);
  padding: var(--space-2-5);
  border: 1px solid var(--border-color-muted);
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--bg-overlay) 40%, transparent);
}

.secure-material-info {
  margin: 0;
  font-size: var(--font-size-xs);
  color: var(--text-secondary);
}

.secure-material-actions {
  display: flex;
  gap: var(--space-sm);
}

.key-actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-sm);
}

.inline-status {
  margin: 0;
  font-size: var(--font-size-xs);
  font-family: var(--font-mono);
  color: var(--text-secondary);
}

.inline-status.ok {
  color: var(--accent-green);
}

.inline-status.warn {
  color: var(--accent-amber-soft);
}

.inline-status.error {
  color: var(--accent-red-soft);
}

.key-list {
  display: grid;
  gap: 0;
  border-radius: var(--radius-md);
  background: var(--bg-raised);
  overflow: hidden;
}

.key-card {
  display: grid;
  gap: var(--space-2-5);
  padding: var(--space-3-5) var(--space-lg);
}

.key-card.expanded {
  background: color-mix(in srgb, var(--bg-overlay) 45%, transparent);
}

.key-card + .key-card {
  border-top: 1px solid var(--border-color-muted);
}

.key-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-lg);
}

.key-info {
  display: grid;
  gap: var(--space-2xs);
  min-width: 0;
}

.key-label {
  font-size: var(--font-size-sm);
  color: var(--text-primary);
  font-weight: var(--weight-semibold);
}

.key-meta {
  font-size: var(--font-size-xs);
  color: var(--text-secondary);
  text-transform: capitalize;
}

.key-card-actions {
  display: inline-flex;
  gap: var(--space-sm);
}

.unlock-editor {
  display: grid;
  gap: var(--space-sm);
  grid-template-columns: minmax(0, 1fr) auto auto;
  align-items: center;
}

.unlock-editor input {
  display: block;
  width: 100%;
  min-width: 0;
  appearance: none;
  -webkit-appearance: none;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-base);
  color: var(--text-primary);
  font-size: var(--font-size-sm);
  padding: var(--space-sm) var(--space-2-5);
  font-family: var(--font-sans);
}

.unlocked-pill {
  margin-left: var(--space-1-5);
  font-size: var(--font-size-2xs);
  color: var(--accent-green);
  font-weight: var(--weight-bold);
  text-transform: uppercase;
  letter-spacing: 0.05em;
}

.security-pill {
  display: inline-flex;
  align-items: center;
  width: fit-content;
  margin-top: var(--space-2xs);
  font-size: var(--font-size-2xs);
  font-weight: var(--weight-bold);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.security-pill.ok {
  color: var(--accent-green);
}

.security-pill.warn {
  color: var(--accent-amber-soft);
}

.key-fingerprint {
  font-family: var(--font-mono);
  font-size: var(--font-size-2xs);
  color: var(--text-tertiary);
}

.btn-spinner {
  width: 12px;
  height: 12px;
  border: 2px solid color-mix(in srgb, currentColor 30%, transparent);
  border-top-color: currentColor;
  border-radius: var(--radius-full);
  animation: spin 0.7s linear infinite;
  margin-right: var(--space-1-5);
}

.status {
  margin: 0;
  color: var(--text-accent);
  font-size: var(--font-size-xs);
  font-family: var(--font-mono);
}

.status-progress {
  color: var(--text-secondary);
}

.empty {
  margin: 0;
  color: var(--text-tertiary);
  font-size: var(--font-size-sm);
}

@media (max-width: 900px) {
  .dropzone {
    flex-direction: column;
    align-items: flex-start;
  }

  .field-grid {
    grid-template-columns: 1fr;
  }

  .secure-material-actions {
    flex-wrap: wrap;
  }

  .unlock-editor {
    grid-template-columns: 1fr;
  }
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
</style>

<style scoped src="./settingsRows.css"></style>
