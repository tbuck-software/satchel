// @vitest-environment jsdom

vi.mock('@/composables/usePageListKeys', () => ({ usePageListKeys: vi.fn() }));
import { defineComponent, nextTick, reactive } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendOutboxItem } from '@/types/outbox';
import { useConfirm } from '@/composables/useConfirm';

type OutboxHarness = {
  items: BackendOutboxItem[];
  loading: boolean;
  error: string | null;
  load: ReturnType<typeof vi.fn>;
  restoreDraft: ReturnType<typeof vi.fn>;
  retry: ReturnType<typeof vi.fn>;
  cancel: ReturnType<typeof vi.fn>;
};

interface UiHarness {
  isSinglePane: boolean;
  registerBackNavigation: ReturnType<typeof vi.fn<(entry: { isOpen: () => boolean; dismiss: () => void }) => () => void>>;
}

const harness = vi.hoisted(() => ({
  ui: null as UiHarness | null,
  outbox: null as OutboxHarness | null,
  composerOpen: vi.fn(),
  composerOpenDraft: vi.fn(),
  restoreDraft: vi.fn(),
  toast: {
    success: vi.fn(),
    info: vi.fn(),
    error: vi.fn(),
  },
  openCertificate: vi.fn(),
}));

vi.mock('@/stores/certificateTrust', () => ({
  useCertificateTrustStore: () => ({ openDetails: harness.openCertificate }),
}));

vi.mock('@/stores/ui', () => ({ useUiStore: () => harness.ui }));

vi.mock('@/stores/outbox', () => ({
  useOutboxStore: () => harness.outbox,
}));

vi.mock('@/stores/composer', () => ({
  useComposerStore: () => ({ open: harness.composerOpen, openDraft: harness.composerOpenDraft }),
}));

vi.mock('@/composables/useToast', () => ({
  useToast: () => harness.toast,
}));

import OutboxView from './OutboxView.vue';

const ListDetailLayoutStub = defineComponent({
  props: { hasDetail: Boolean },
  template: '<div data-test="layout"><slot name="list" /><slot name="detail" /></div>',
});

const PaneHeaderStub = defineComponent({
  props: {
    title: { type: String, required: true },
    subtitle: { type: String, default: '' },
    count: { type: Number, default: undefined },
  },
  template: `
    <header data-test="pane-header" :data-title="title" :data-subtitle="subtitle" :data-count="count">
      <slot name="actions" />
    </header>
  `,
});

const SectionHeadingStub = defineComponent({
  props: {
    label: { type: String, required: true },
    count: { type: Number, default: undefined },
  },
  template: '<h3 class="section-heading__label">{{ label }} <span>{{ count }}</span></h3>',
});

const AppButtonStub = defineComponent({
  inheritAttrs: false,
  props: {
    disabled: Boolean,
    title: { type: String, default: undefined },
  },
  emits: ['click'],
  template: '<button class="app-button" v-bind="$attrs" :title="title" :disabled="disabled" @click="$emit(\'click\', $event)"><slot /></button>',
});

const IconButtonStub = defineComponent({
  inheritAttrs: false,
  props: {
    disabled: Boolean,
    title: { type: String, default: undefined },
  },
  emits: ['click'],
  template: '<button class="icon-button" v-bind="$attrs" :title="title" :aria-label="title" :disabled="disabled" @click="$emit(\'click\', $event)"><slot /></button>',
});

const ErrorStateStub = defineComponent({
  props: {
    title: { type: String, required: true },
    detail: { type: String, default: undefined },
  },
  emits: ['retry'],
  template: `
    <div data-test="error-state" role="alert">
      <strong>{{ title }}</strong><span>{{ detail }}</span>
      <button data-test="error-retry" @click="$emit('retry')">retry</button>
    </div>
  `,
});

const EmptyStateStub = defineComponent({
  props: {
    title: { type: String, required: true },
    description: { type: String, required: true },
  },
  template: '<div data-test="empty-state"><strong>{{ title }}</strong><span>{{ description }}</span></div>',
});

const SkeletonRowStub = defineComponent({
  props: { count: { type: Number, required: true } },
  template: '<div data-test="skeleton" :data-count="count" />',
});

const AvatarStub = defineComponent({
  props: { name: { type: String, required: true } },
  template: '<span class="avatar" :data-name="name" />',
});

const TimeAgoStub = defineComponent({
  props: {
    date: { type: String, required: true },
    title: { type: String, default: undefined },
  },
  template: '<time class="time-ago" :title="title">{{ date }}</time>',
});

function makeItem(overrides: Partial<BackendOutboxItem> = {}): BackendOutboxItem {
  return {
    id: 'item-1',
    account_id: 'account-1',
    action_type: 'send_message',
    status: 'pending',
    retry_count: 0,
    created_at: '2026-08-30T10:00:00.000Z',
    updated_at: '2026-08-30T10:00:00.000Z',
    last_error: null,
    next_retry_at: null,
    scheduled_for: null,
    subject: 'A subject',
    recipients: ['person@example.com'],
    ...overrides,
  };
}

function render() {
  return mount(OutboxView, {
    global: {
      stubs: {
        AppButton: AppButtonStub,
        Avatar: AvatarStub,
        EmptyState: EmptyStateStub,
        ErrorState: ErrorStateStub,
        IconButton: IconButtonStub,
        ListDetailLayout: ListDetailLayoutStub,
        PaneHeader: PaneHeaderStub,
        SectionHeading: SectionHeadingStub,
        SkeletonRow: SkeletonRowStub,
        TimeAgo: TimeAgoStub,
      },
    },
  });
}

function resetHarness(items: BackendOutboxItem[] = []) {
  harness.ui = reactive({
    isSinglePane: false,
    registerBackNavigation: vi.fn((_entry: { isOpen: () => boolean; dismiss: () => void }) => vi.fn()),
  });
  harness.outbox = reactive({
    restoreDraft: harness.restoreDraft,
    items,
    loading: false,
    error: null,
    load: vi.fn(),
    retry: vi.fn().mockResolvedValue(undefined),
    cancel: vi.fn().mockResolvedValue(undefined),
  });
  harness.composerOpen.mockReset();
  harness.composerOpenDraft.mockReset();
  harness.restoreDraft.mockReset();
  harness.toast.success.mockReset();
  harness.toast.info.mockReset();
  harness.toast.error.mockReset();
}

describe('OutboxView', () => {
  beforeEach(() => {
    useConfirm().answer(false);
    resetHarness();
  });

  it('starts single-pane navigation at the queue and returns through Back or system Back', async () => {
    resetHarness([makeItem({ id: 'one' }), makeItem({ id: 'two', subject: 'Second item' })]);
    harness.ui!.isSinglePane = true;
    const wrapper = render();
    const layout = wrapper.getComponent(ListDetailLayoutStub);
    const navigation = harness.ui!.registerBackNavigation.mock.calls[0]![0];
    expect(layout.props('hasDetail')).toBe(false);
    await wrapper.findAll('.row')[1]!.trigger('click');
    expect(layout.props('hasDetail')).toBe(true);
    expect(wrapper.get('.detail__subject').text()).toBe('Second item');
    expect(navigation.isOpen()).toBe(true);
    await wrapper.get('.detail__header .icon-button').trigger('click');
    expect(layout.props('hasDetail')).toBe(false);
    await wrapper.findAll('.row')[0]!.trigger('click');
    navigation.dismiss();
    await nextTick();
    expect(layout.props('hasDetail')).toBe(false);
    expect(navigation.isOpen()).toBe(false);
    const unregister = harness.ui!.registerBackNavigation.mock.results[0]!.value;
    wrapper.unmount();
    expect(unregister).toHaveBeenCalledOnce();
  });

  it('offers the refused certificate of the outgoing server and retries once it is trusted', async () => {
    const refusal = JSON.stringify({
      key: 'backend.errors.tlsCertificateRejected',
      params: {
        reason: 'pinChanged', host: '127.0.0.1', port: '1025', protocol: 'smtp',
        fingerprint: 'AB:CD', subject: 'CN=bridge', issuer: 'CN=bridge',
        notBefore: '2026-01-01T00:00:00Z', notAfter: '2027-01-01T00:00:00Z',
        exceptionAllowed: false, pinAllowed: true, refusalId: 'refusal-1',
      },
    });
    harness.openCertificate.mockReset();
    harness.outbox!.items = [makeItem({ last_error: refusal, retry_count: 1 })];

    const wrapper = render();

    expect(wrapper.get('.row__reason').text()).toContain('127.0.0.1:1025');
    await wrapper.get('[data-test="outbox-review-certificate"]').trigger('click');
    const [accountId, opened] = harness.openCertificate.mock.calls[0]!;
    expect(accountId).toBe('account-1');
    expect(opened.rejection).toMatchObject({ protocol: 'smtp', port: '1025', fingerprint: 'AB:CD' });
    expect(harness.outbox!.retry).not.toHaveBeenCalled();
    await opened.trusted();
    expect(harness.outbox!.retry).toHaveBeenCalledWith('item-1');
  });

  it('groups statuses in attention order and folds unknown statuses into the queue', () => {
    harness.outbox!.items = [
      makeItem({ id: 'pending', status: 'pending', subject: 'Pending' }),
      makeItem({ id: 'failed', status: 'failed', subject: 'Failed' }),
      makeItem({ id: 'delivered', status: 'delivered', subject: 'Delivered' }),
      makeItem({ id: 'unknown', status: 'provider_state', subject: 'Unknown' }),
    ];

    const wrapper = render();

    expect(wrapper.findAll('.group .section-heading__label').map((heading) => heading.text())).toEqual([
      'Sent · local save failed 1',
      'Failed 1',
      'Queued 2',
    ]);
    expect(wrapper.findAll('.row').map((row) => row.find('.row__subject').text())).toEqual([
      'Delivered',
      'Failed',
      'Pending',
      'Unknown',
    ]);
    expect(wrapper.get('[data-test="pane-header"]').attributes('data-subtitle')).toBe('2 need attention');
    expect(wrapper.get('[data-test="pane-header"]').attributes('data-count')).toBe('4');
  });

  it('marks scheduled work overdue and exposes delivery warnings in the selected detail', async () => {
    harness.outbox!.items = [
      makeItem({
        id: 'scheduled',
        status: 'scheduled',
        scheduled_for: '2020-01-01T10:00:00.000Z',
        subject: 'Scheduled mail',
      }),
      makeItem({
        id: 'warning',
        status: 'delivery_unknown',
        subject: 'Uncertain mail',
        submission_started_at: '2026-08-31T08:59:59.000Z',
        updated_at: '2026-08-31T09:00:00.000Z',
      }),
    ];

    const wrapper = render();

    expect(wrapper.findAll('.group .section-heading__label').map((heading) => heading.text())).toContain('Overdue 1');
    const scheduledRow = wrapper.findAll('.row').find(
      (row) => row.get('.row__subject').text() === 'Scheduled mail',
    )!;
    const warningRow = wrapper.findAll('.row').find(
      (row) => row.get('.row__subject').text() === 'Uncertain mail',
    )!;
    expect(scheduledRow.get('.row__time').text()).toBe('Overdue');
    expect(warningRow.find('.row__marker svg').exists()).toBe(true);

    await warningRow.trigger('click');

    expect(wrapper.get('.detail__status').text()).toBe('Delivery status uncertain');
    expect(wrapper.get('.detail__subject').text()).toBe('Uncertain mail');
    expect(wrapper.get('.detail__line').text()).toContain('person@example.com');
    const detailActions = wrapper.findAll('.detail__actions .app-button');
    expect(detailActions.map((button) => button.text())).toEqual([
      'Open as draft',
      'Close warning',
    ]);
    expect(detailActions[1]!.attributes('disabled')).toBeUndefined();
  });

  it('states a failure in the row and keeps queued work quiet', async () => {
    harness.outbox!.items = [
      makeItem({ id: 'failed', status: 'failed', retry_count: 2, last_error: 'Target folder no longer exists' }),
      makeItem({ id: 'queued', status: 'pending', subject: 'Queued mail', recipients: ['a@example.com', 'b@example.com'] }),
    ];
    const wrapper = render();
    const [failedRow, queuedRow] = wrapper.findAll('.row');

    expect(failedRow!.get('.row__reason').text()).toBe('Target folder no longer exists');
    expect(failedRow!.findAll('.row__fix .app-button').map((button) => button.text())).toEqual([
      'Send again',
      'Discard',
    ]);
    expect(failedRow!.get('.row__attempts').text()).toBe('2 attempts');
    expect(failedRow!.get('.row__marker').classes()).toContain('row__marker--danger');

    expect(queuedRow!.get('.row__who').text()).toBe('To a@example.com, b@example.com');
    expect(queuedRow!.find('.row__fix').exists()).toBe(false);
    expect(queuedRow!.find('.row__marker').exists()).toBe(false);
    expect(queuedRow!.find('.row__quick .icon-button[title="Discard"]').exists()).toBe(true);

    expect(failedRow!.attributes('aria-current')).toBe('true');
    await queuedRow!.trigger('click');
    expect(queuedRow!.attributes('aria-current')).toBe('true');
    expect(failedRow!.attributes('aria-current')).toBeUndefined();
  });

  it('offers retry and discard for a failed flag change but only retry for a Sent copy', async () => {
    harness.outbox!.items = [
      makeItem({ id: 'flags', action_type: 'remote_mutation', mutation_kind: 'flags', status: 'failed', subject: 'Invoice', recipients: [], last_error: 'timeout' }),
      makeItem({ id: 'sent', action_type: 'remote_mutation', mutation_kind: 'append_sent', status: 'failed', subject: null, recipients: [], last_error: 'timeout' }),
    ];
    const wrapper = render();
    const rows = wrapper.findAll('.row');
    const flagsRow = rows.find((row) => row.get('.row__who').text() === 'Read or star status')!;
    const sentRow = rows.find((row) => row.get('.row__who').text() === 'File sent copy')!;

    expect(flagsRow.get('.row__subject').text()).toBe('Invoice');
    expect(flagsRow.findAll('.row__fix .app-button').map((button) => button.text())).toEqual(['Try again', 'Discard']);
    expect(sentRow.findAll('.row__fix .app-button').map((button) => button.text())).toEqual(['Try again']);

    await flagsRow.trigger('click');
    expect(wrapper.get('.move-discard-hint').text()).toContain('The server keeps its current state');
    await flagsRow.findAll('.row__fix .app-button')[1]!.trigger('click');
    expect(harness.outbox!.cancel).toHaveBeenCalledWith('flags');
    await sentRow.trigger('click');
    expect(wrapper.get('.move-discard-hint').text()).toContain('retried but not discarded');
  });

  it.each(['delete', 'delete_draft'])('explains that discarding %s does not restore removed mail', async (mutationKind) => {
    harness.outbox!.items = [makeItem({ id: 'delete', action_type: 'remote_mutation', mutation_kind: mutationKind, status: 'failed', recipients: [], last_error: 'timeout' })];
    const wrapper = render();
    await wrapper.get('.row').trigger('click');
    expect(wrapper.get('.move-discard-hint').text()).toContain('Messages already removed from this device are not restored');
    expect(wrapper.get('.move-discard-hint').text()).toContain('Any remaining server copies are kept');
    expect(wrapper.get('.move-discard-hint').text()).not.toContain('the next sync');
    await wrapper.get('.row').findAll('.row__fix .app-button')[1]!.trigger('click');
    expect(harness.outbox!.cancel).toHaveBeenCalledWith('delete');
  });

  it('requires explicit confirmation to discard a held Sent copy and shows its prior failure', async () => {
    harness.outbox!.items = [makeItem({
      id: 'held-copy',
      action_type: 'remote_mutation',
      mutation_kind: 'append_sent',
      status: 'failed',
      last_error: 'backend.errors.sentCopyHeldAfterRestore',
      pre_restore_error: 'Sent folder missing',
    })];
    const wrapper = render();
    const confirm = useConfirm();
    const detailDiscard = wrapper.findAll('.detail__actions .app-button').find((button) => button.text() === 'Discard')!;
    const rowDiscard = wrapper.findAll('.row__fix .app-button').find((button) => button.text() === 'Discard')!;
    expect(wrapper.get('.detail').text()).toContain('Sent folder missing');

    await detailDiscard.trigger('click');
    expect(confirm.state.pending?.body).toContain("provider's Sent folder");
    expect(confirm.state.pending?.tone).toBe('danger');
    expect(harness.outbox!.cancel).not.toHaveBeenCalled();
    confirm.answer(false);
    await flushPromises();
    expect(harness.outbox!.cancel).not.toHaveBeenCalled();

    await rowDiscard.trigger('click');
    expect(confirm.state.pending?.body).toContain('never be filed');
    confirm.answer(true);
    await flushPromises();
    expect(harness.outbox!.cancel).toHaveBeenCalledExactlyOnceWith('held-copy');
  });

  it('retries a failed item once at a time and confirms success', async () => {
    harness.outbox!.items = [makeItem({ id: 'failed', status: 'failed', last_error: 'timeout' })];
    let resolveRetry!: () => void;
    harness.outbox!.retry.mockReturnValueOnce(new Promise<void>((resolve) => {
      resolveRetry = resolve;
    }));
    const wrapper = render();
    const retryButton = wrapper.get('.row .app-button');

    await retryButton.trigger('click');
    await nextTick();
    expect(harness.outbox!.retry).toHaveBeenCalledOnce();
    expect(harness.outbox!.retry).toHaveBeenCalledWith('failed');
    expect(retryButton.attributes('disabled')).toBeDefined();
    expect(wrapper.get('.row').classes()).toContain('row--busy');

    await retryButton.trigger('click');
    expect(harness.outbox!.retry).toHaveBeenCalledOnce();

    resolveRetry();
    await flushPromises();

    expect(harness.toast.success).toHaveBeenCalledWith('Queued again.');
    expect(retryButton.attributes('disabled')).toBeUndefined();
    expect(wrapper.get('.row').classes()).not.toContain('row--busy');
  });

  it('guards cancellation while busy and reports a failed discard', async () => {
    harness.outbox!.items = [makeItem({ id: 'pending', status: 'pending' })];
    let rejectCancel!: (error: Error) => void;
    harness.outbox!.cancel.mockReturnValueOnce(new Promise<void>((_, reject) => {
      rejectCancel = reject;
    }));
    const wrapper = render();
    const discardButton = wrapper.get('.row .icon-button[title="Discard"]');

    await discardButton.trigger('click');
    await nextTick();
    expect(harness.outbox!.cancel).toHaveBeenCalledOnce();
    expect(harness.outbox!.cancel).toHaveBeenCalledWith('pending');
    expect(discardButton.attributes('disabled')).toBeDefined();

    await discardButton.trigger('click');
    expect(harness.outbox!.cancel).toHaveBeenCalledOnce();

    rejectCancel(new Error('offline'));
    await flushPromises();

    expect(harness.toast.error).toHaveBeenCalledWith('Could not discard it: offline');
    expect(discardButton.attributes('disabled')).toBeUndefined();
  });

  it('reopens the full snapshot of a send held after restore', async () => {
    harness.outbox!.items = [makeItem({
      id: 'held',
      status: 'failed',
      last_error: 'backend.errors.outgoingSendHeldAfterRestore',
      attachments: [{ filename: 'offer.pdf', mime_type: 'application/pdf', size: 12 }],
    })];
    harness.restoreDraft.mockResolvedValue({ id: 'restored-draft' });
    const wrapper = render();

    await wrapper.get('[data-test="outbox-open-as-draft"]').trigger('click');
    await flushPromises();

    expect(harness.restoreDraft).toHaveBeenCalledWith('held');
    expect(harness.composerOpenDraft).toHaveBeenCalledWith('restored-draft');
    expect(harness.composerOpen).not.toHaveBeenCalled();
    expect(harness.outbox!.retry).not.toHaveBeenCalled();
  });

  it('rescues the text of an ambiguous mail into the composer', async () => {
    harness.outbox!.items = [
      makeItem({
        id: 'unknown',
        status: 'delivery_unknown',
        submission_started_at: '2026-08-30T10:00:01.000Z',
        subject: 'Angebot',
        recipients: ['a@x.de'],
        cc: ['c@x.de'],
        bcc: ['b@x.de'],
        body: 'Guten Tag,',
        body_html: '<p>Guten Tag,</p>',
        attachments: [{ filename: 'offer.pdf', mime_type: 'application/pdf', size: 12 }],
      }),
    ];

    const wrapper = render();
    await nextTick();

    await wrapper.get('[data-test="outbox-open-as-draft"]').trigger('click');

    expect(harness.composerOpen).toHaveBeenCalledWith({
      mode: 'new',
      to: ['a@x.de'],
      cc: ['c@x.de'],
      bcc: ['b@x.de'],
      subject: 'Angebot',
      body: 'Guten Tag,',
      bodyHtml: '<p>Guten Tag,</p>',
    });
    expect(harness.toast.info).toHaveBeenCalledWith(
      'The draft is open. 1 attachment was not kept — add it again.',
    );
  });

  it('offers a retry for a send that crashed before the provider saw it', async () => {
    harness.outbox!.items = [
      makeItem({ id: 'untransmitted', status: 'delivery_unknown', submission_started_at: null }),
    ];

    const wrapper = render();
    await nextTick();

    expect(wrapper.find('.detail__actions .app-button').text()).toBe('Send now');
  });

  it('loads on mount and distinguishes loading from an empty queue', async () => {
    harness.outbox!.loading = true;
    const wrapper = render();

    expect(harness.outbox!.load).toHaveBeenCalledOnce();
    expect(wrapper.get('[data-test="skeleton"]').attributes('data-count')).toBe('3');
    expect(wrapper.find('.outbox__body [data-test="empty-state"]').exists()).toBe(false);

    harness.outbox!.loading = false;
    await nextTick();

    expect(wrapper.get('.outbox__body [data-test="empty-state"] strong').text()).toBe('The outbox is empty');
  });

  it('shows a failed load instead of the empty state and reloads on retry', async () => {
    harness.outbox!.error = 'db is locked';
    const wrapper = render();

    const errorState = wrapper.get('.outbox__body [data-test="error-state"]');
    expect(errorState.attributes('role')).toBe('alert');
    expect(errorState.get('strong').text()).toBe('The outbox could not be loaded.');
    expect(errorState.get('span').text()).toBe('db is locked');
    expect(wrapper.find('.outbox__body [data-test="empty-state"]').exists()).toBe(false);
    expect(wrapper.get('[data-test="pane-header"]').attributes('data-subtitle')).toBe(
      'The outbox could not be loaded.',
    );

    harness.outbox!.load.mockClear();
    await errorState.get('[data-test="error-retry"]').trigger('click');

    expect(harness.outbox!.load).toHaveBeenCalledOnce();
  });
});
