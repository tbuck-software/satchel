<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import { Plus, X } from 'lucide';
import { useContactCardsStore, emptyCardFields } from '@/stores/contactCards';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { backendErrorLabel } from '@/utils/backendErrorLabels';
import type { BackendContactCard, CardFields } from '@/types/contacts';
import ModalShell from '@/components/ui/ModalShell.vue';
import PaneHeader from '@/components/ui/PaneHeader.vue';
import AppButton from '@/components/ui/AppButton.vue';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import IconButton from '@/components/ui/IconButton.vue';
import SectionHeading from '@/components/ui/SectionHeading.vue';
import AppCheckbox from '@/components/ui/AppCheckbox.vue';
import ContactSyncNotice from '@/components/contacts/ContactSyncNotice.vue';

const props = defineProps<{
  /** The card to edit; none creates one. */
  cardId?: string | null;
  /** Pre-filled values for a new card, e.g. a correspondent promoted to a contact. */
  seed?: Partial<CardFields>;
}>();
const emit = defineEmits<{ dismiss: [] }>();

const { t } = useI18n();
const cards = useContactCardsStore();
const ui = useUiStore();
const toast = useToast();

const KINDS = ['home', 'work', 'mobile', 'fax', 'other'] as const;

const card = computed(() => (props.cardId ? cards.byId.get(props.cardId) ?? null : null));
// Store state is reactive; a JSON copy detaches it where structuredClone throws on proxies.
function formFor(source: BackendContactCard | null): CardFields {
  const next: CardFields = JSON.parse(JSON.stringify({ ...emptyCardFields(), ...(source?.fields ?? props.seed) }));
  if (!next.emails.length) next.emails.push({ value: '', kind: null, primary: true });
  return next;
}
const form = ref<CardFields>(formFor(card.value));
const categoriesText = ref(form.value.categories.join(', '));
const destination = ref<string>(card.value?.account_id ?? '');
/** What the form was opened on: the version to save against, and the values to tell what the user changed. */
let openedRevision: number | null = card.value?.revision ?? null;
let openedEtag: string | null = card.value?.etag ?? null;
let opened: CardFields = emptyCardFields();
// A card opened by id before the list was read: fetch it, then fill the form.
const loading = ref(!!props.cardId && !card.value);
const missing = ref(false);
onMounted(async () => {
  if (!loading.value || !props.cardId) return;
  const found = await cards.loadCard(props.cardId);
  if (found) {
    form.value = formFor(found);
    categoriesText.value = form.value.categories.join(', ');
    destination.value = found.account_id ?? '';
    openedRevision = found.revision;
    openedEtag = found.etag ?? null;
    opened = toPayload();
  } else {
    missing.value = true;
  }
  loading.value = false;
});
const saving = ref(false);
const allowing = ref(false);

// The id this editor was opened with decides edit or create, never what the store holds now.
const openedId = props.cardId ?? null;
const isNew = computed(() => !openedId);
/** The card was removed while the form was open: saving would have to create it again. */
const gone = computed(() => !!openedId && !loading.value && !missing.value && !card.value);
const blocked = computed(() => card.value?.sync_state === 'conflict');
const target = computed(() => {
  const id = isNew.value ? destination.value : card.value?.account_id;
  return id ? cards.destinations.find((item) => item.account_id === id) ?? null : null;
});
const needsPermission = computed(() => !!target.value && !target.value.can_write);
const canSave = computed(() => !saving.value && !loading.value && !missing.value && !gone.value && !blocked.value && !needsPermission.value);
const providerKey = computed(() => (isNew.value ? target.value?.provider : card.value?.provider) ?? 'local');
// Google has groups of its own instead of free-text categories.
const showCategories = computed(() => providerKey.value !== 'google');
const accountId = computed(() => (isNew.value ? destination.value : card.value?.account_id) || null);
const accountGroups = computed(() => (providerKey.value === 'google'
  ? cards.groups.filter((group) => group.account_id === accountId.value && !group.system)
  : []));
function setGroup(resourceName: string, member: boolean) {
  const others = form.value.groups.filter((item) => item !== resourceName);
  form.value.groups = (member ? [...others, resourceName] : others).sort();
}
onMounted(() => void cards.loadGroups());
const notesLabel = computed(() => (providerKey.value === 'local'
  ? t('contacts.editor.notes')
  : t('contacts.editor.providerNotes', { provider: t(`contacts.providers.${providerKey.value}`) })));

opened = toPayload();

function dismiss() {
  if (!saving.value) emit('dismiss');
}
onBeforeUnmount(ui.registerOverlay({ isOpen: () => true, dismiss }));

function setPrimary(index: number) {
  form.value.emails.forEach((item, i) => { item.primary = i === index; });
}
function removeEmail(index: number) {
  const [removed] = form.value.emails.splice(index, 1);
  if (removed?.primary && form.value.emails[0]) form.value.emails[0].primary = true;
}
function addEmail() {
  form.value.emails.push({ value: '', kind: null, primary: false });
}
const addPhone = () => form.value.phones.push({ value: '', kind: null });
const addAddress = () => form.value.addresses.push({ kind: null, street: null, city: null, region: null, postal_code: null, country: null });

async function allow() {
  if (!target.value || allowing.value) return;
  allowing.value = true;
  try {
    await cards.allowWriting(target.value.account_id);
  } catch (cause) {
    toast.error(t('contacts.editor.allowFailed', { error: backendErrorLabel(cause) }));
  } finally {
    allowing.value = false;
  }
}

function toPayload(): CardFields {
  const text = (value: string | null | undefined) => value?.trim() || null;
  const emails = form.value.emails.filter((item) => item.value.trim());
  return {
    ...form.value,
    display_name: text(form.value.display_name),
    given_name: text(form.value.given_name),
    family_name: text(form.value.family_name),
    organization: text(form.value.organization),
    job_title: text(form.value.job_title),
    birthday: text(form.value.birthday),
    notes: text(form.value.notes),
    emails: emails.map((item) => ({ ...item, kind: item.kind || null })),
    phones: form.value.phones.filter((item) => item.value.trim()).map((item) => ({ ...item, kind: item.kind || null })),
    addresses: form.value.addresses
      .filter((item) => [item.street, item.city, item.region, item.postal_code, item.country].some((v) => v?.trim()))
      .map((item) => ({
        kind: item.kind || null,
        street: text(item.street), city: text(item.city), region: text(item.region),
        postal_code: text(item.postal_code), country: text(item.country),
      })),
    categories: showCategories.value ? categoriesText.value.split(',').map((item) => item.trim()).filter(Boolean) : form.value.categories,
    // Another account's groups mean nothing to a new card's destination.
    groups: providerKey.value === 'google'
      ? form.value.groups.filter((item) => !isNew.value || accountGroups.value.some((group) => group.resource_name === item))
      : form.value.groups,
  };
}

const FIELD_GROUPS = [
  'display_name', 'given_name', 'family_name', 'organization', 'job_title', 'birthday', 'notes',
  'emails', 'phones', 'addresses', 'categories', 'groups',
] as const;

/** The groups of the card the user changed; the backend keeps the rest as the card holds them now. */
function changedGroups(next: CardFields): string[] {
  return FIELD_GROUPS.filter((key) => JSON.stringify(next[key]) !== JSON.stringify(opened[key]));
}

// A name is enough; an email is needed only when there is no name to show.
const hasName = computed(() => [form.value.display_name, form.value.given_name, form.value.family_name].some((value) => value?.trim()));

async function save() {
  if (gone.value) {
    toast.error(t('contacts.editor.notFound'));
    return;
  }
  if (!canSave.value) return;
  const fields = toPayload();
  const changed = isNew.value ? null : changedGroups(fields);
  if (changed && !changed.length) {
    emit('dismiss');
    return;
  }
  saving.value = true;
  try {
    const saved = await cards.save({
      id: openedId,
      accountId: isNew.value ? destination.value || null : null,
      fields,
      changed,
      baseRevision: isNew.value ? null : openedRevision,
      baseEtag: isNew.value ? null : openedEtag,
    });
    // The card moved on while this form was open: nothing was merged, the user picks a side.
    if (saved.sync_state === 'conflict') toast.warning(t('contacts.editor.changedMeanwhile'));
    else toast.success(t('contacts.add.saved'));
    emit('dismiss');
  } catch (cause) {
    toast.error(`${t('contacts.add.failed')} ${backendErrorLabel(cause)}`);
  } finally {
    saving.value = false;
  }
}

const title = computed(() => (isNew.value ? t('contacts.add.title') : t('contacts.editor.editTitle')));
</script>

<template>
  <ModalShell :label="title" width="560px" height="auto" @dismiss="dismiss">
    <PaneHeader :title="title" />
    <form class="editor" @submit.prevent="save">
      <ContactSyncNotice v-if="card" :card="card" @changed="emit('dismiss')" />
      <p v-if="loading" role="status">{{ t('common.loading') }}</p>
      <AppBanner v-if="missing || gone" tone="danger" variant="card" :title="t('contacts.editor.notFound')" />

      <label v-if="isNew && cards.destinations.length">
        {{ t('contacts.editor.saveTo') }}
        <select v-model="destination" :disabled="saving">
          <option value="">{{ t('contacts.editor.localOnly') }}</option>
          <option v-for="item in cards.destinations" :key="item.account_id" :value="item.account_id">{{ item.email }}</option>
        </select>
      </label>
      <AppBanner
        v-if="needsPermission && target"
        tone="warning"
        variant="card"
        :title="t('contacts.editor.needsPermission', { email: target.email })"
      >
        <template #actions>
          <AppButton size="sm" variant="secondary" :disabled="allowing" @click="allow">{{ t('contacts.editor.allowEditing') }}</AppButton>
        </template>
      </AppBanner>

      <fieldset :disabled="saving || blocked || loading || missing || gone">
        <SectionHeading :label="t('contacts.fields.display_name')" />
        <label>{{ t('contacts.add.name') }}<input v-model="form.display_name" autocomplete="name" /></label>
        <div class="row2">
          <label>{{ t('contacts.editor.firstName') }}<input v-model="form.given_name" autocomplete="given-name" /></label>
          <label>{{ t('contacts.editor.lastName') }}<input v-model="form.family_name" autocomplete="family-name" /></label>
        </div>

        <SectionHeading :label="t('contacts.editor.sectionEmails')" />
        <div v-for="(item, index) in form.emails" :key="index" class="line">
          <label class="grow">{{ t('contacts.add.email') }}<input v-model="item.value" type="email" autocomplete="email" :required="index === 0 && !hasName" /></label>
          <label>{{ t('contacts.editor.kind') }}
            <select v-model="item.kind">
              <option :value="null">{{ t('contacts.kinds.none') }}</option>
              <option v-for="kind in KINDS" :key="kind" :value="kind">{{ t(`contacts.kinds.${kind}`) }}</option>
            </select>
          </label>
          <label v-if="form.emails.length > 1" class="check">
            <input type="radio" name="primary-email" :checked="item.primary" @change="setPrimary(index)" />
            {{ t('contacts.editor.primary') }}
          </label>
          <IconButton v-if="form.emails.length > 1" :title="t('contacts.editor.removeEmail', { n: index + 1 })" :aria-label="t('contacts.editor.removeEmail', { n: index + 1 })" @click="removeEmail(index)">
            <AppIcon :icon="X" />
          </IconButton>
        </div>
        <AppButton variant="ghost" size="sm" @click="addEmail"><template #icon><AppIcon :icon="Plus" /></template>{{ t('contacts.editor.addEmail') }}</AppButton>

        <SectionHeading :label="t('contacts.editor.sectionPhones')" />
        <div v-for="(item, index) in form.phones" :key="index" class="line">
          <label class="grow">{{ t('contacts.editor.phone') }}<input v-model="item.value" type="tel" autocomplete="tel" /></label>
          <label>{{ t('contacts.editor.kind') }}
            <select v-model="item.kind">
              <option :value="null">{{ t('contacts.kinds.none') }}</option>
              <option v-for="kind in KINDS" :key="kind" :value="kind">{{ t(`contacts.kinds.${kind}`) }}</option>
            </select>
          </label>
          <IconButton :title="t('contacts.editor.removePhone', { n: index + 1 })" :aria-label="t('contacts.editor.removePhone', { n: index + 1 })" @click="form.phones.splice(index, 1)">
            <AppIcon :icon="X" />
          </IconButton>
        </div>
        <AppButton variant="ghost" size="sm" @click="addPhone"><template #icon><AppIcon :icon="Plus" /></template>{{ t('contacts.editor.addPhone') }}</AppButton>

        <SectionHeading :label="t('contacts.editor.sectionWork')" />
        <div class="row2">
          <label>{{ t('contacts.editor.organization') }}<input v-model="form.organization" autocomplete="organization" /></label>
          <label>{{ t('contacts.editor.jobTitle') }}<input v-model="form.job_title" autocomplete="organization-title" /></label>
        </div>
        <label>{{ t('contacts.editor.birthday') }}<input v-model="form.birthday" pattern="(\d{4}|-)-\d{2}-\d{2}" /></label>

        <SectionHeading :label="t('contacts.editor.sectionAddresses')" />
        <div v-for="(item, index) in form.addresses" :key="index" class="address">
          <div class="line">
            <label class="grow">{{ t('contacts.editor.street') }}<input v-model="item.street" autocomplete="street-address" /></label>
            <label>{{ t('contacts.editor.kind') }}
              <select v-model="item.kind">
                <option :value="null">{{ t('contacts.kinds.none') }}</option>
                <option v-for="kind in ['home', 'work', 'other']" :key="kind" :value="kind">{{ t(`contacts.kinds.${kind}`) }}</option>
              </select>
            </label>
            <IconButton :title="t('contacts.editor.removeAddress', { n: index + 1 })" :aria-label="t('contacts.editor.removeAddress', { n: index + 1 })" @click="form.addresses.splice(index, 1)">
              <AppIcon :icon="X" />
            </IconButton>
          </div>
          <div class="row2">
            <label>{{ t('contacts.editor.postalCode') }}<input v-model="item.postal_code" autocomplete="postal-code" /></label>
            <label>{{ t('contacts.editor.city') }}<input v-model="item.city" autocomplete="address-level2" /></label>
          </div>
          <div class="row2">
            <label>{{ t('contacts.editor.region') }}<input v-model="item.region" autocomplete="address-level1" /></label>
            <label>{{ t('contacts.editor.country') }}<input v-model="item.country" autocomplete="country-name" /></label>
          </div>
        </div>
        <AppButton variant="ghost" size="sm" @click="addAddress"><template #icon><AppIcon :icon="Plus" /></template>{{ t('contacts.editor.addAddress') }}</AppButton>

        <label v-if="showCategories">{{ t('contacts.editor.groups') }}<input v-model="categoriesText" :placeholder="t('contacts.editor.groupsHint')" /></label>
        <template v-if="accountGroups.length">
          <SectionHeading :label="t('contacts.editor.groups')" />
          <div class="group-list">
            <AppCheckbox
              v-for="group in accountGroups"
              :key="group.resource_name"
              :model-value="form.groups.includes(group.resource_name)"
              :disabled="saving || blocked"
              @update:model-value="setGroup(group.resource_name, $event)"
            >
              {{ group.name }}
            </AppCheckbox>
          </div>
        </template>
        <label>{{ notesLabel }}<textarea v-model="form.notes" rows="3" /></label>
      </fieldset>

      <div class="actions">
        <AppButton variant="ghost" :disabled="saving" @click="dismiss">{{ t('common.cancel') }}</AppButton>
        <AppButton variant="primary" type="submit" :disabled="!canSave">{{ t('common.save') }}</AppButton>
      </div>
    </form>
  </ModalShell>
</template>

<style scoped>
.group-list {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-sm) var(--space-lg);
}
.editor {
  display: grid;
  gap: var(--space-md);
  max-height: 70vh;
  padding: var(--space-lg);
  overflow-y: auto;
}
fieldset {
  display: grid;
  gap: var(--space-md);
  min-width: 0;
  margin: 0;
  padding: 0;
  border: 0;
}
label {
  display: grid;
  gap: var(--space-sm);
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
}
input:not([type='radio']),
select,
textarea {
  width: 100%;
  box-sizing: border-box;
  padding: var(--space-2-5) var(--space-md);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-raised);
  color: var(--text-primary);
  font: inherit;
}
.row2 {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--space-md);
}
.line {
  display: flex;
  align-items: end;
  gap: var(--space-sm);
}
.line .grow { flex: 1; min-width: 0; }
.check {
  display: flex;
  align-items: center;
  gap: var(--space-xs);
  white-space: nowrap;
}
.address {
  display: grid;
  gap: var(--space-sm);
}
.actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-sm);
}
@media (max-width: 767px) {
  .row2 { grid-template-columns: minmax(0, 1fr); }
  .editor { max-height: none; }
}
</style>
