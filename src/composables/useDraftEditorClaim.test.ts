// @vitest-environment jsdom
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { defineComponent, ref } from 'vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useDraftEditorClaim } from './useDraftEditorClaim';

const backend = vi.hoisted(() => ({
  backendClaimDraftEditor: vi.fn(),
  backendReleaseDraftEditor: vi.fn(),
  backendCommandsAvailable: () => true,
}));
vi.mock('@/services/backend', () => backend);
enableAutoUnmount(afterEach);

describe('changing the draft in an open editor', () => {
  it.each([true, false])('settles an obsolete claim (granted: %s) before claiming the recovered draft', async (granted) => {
    let finish!: (value: boolean) => void;
    const obsolete = new Promise<boolean>((resolve) => { finish = resolve; });
    backend.backendClaimDraftEditor.mockReset().mockResolvedValue(true).mockReturnValueOnce(obsolete);
    backend.backendReleaseDraftEditor.mockReset().mockResolvedValue(undefined);
    const draftId = ref<string | null>('draft-current');
    const onRefused = vi.fn();
    mount(defineComponent({
      setup() {
        useDraftEditorClaim(draftId, { onRefused });
        return () => null;
      },
    }));
    await flushPromises();
    expect(backend.backendClaimDraftEditor).toHaveBeenCalledExactlyOnceWith('draft-current');

    draftId.value = null;
    draftId.value = 'draft-recovered';
    finish(granted);
    await flushPromises();

    expect(onRefused).not.toHaveBeenCalled();
    expect(backend.backendClaimDraftEditor).toHaveBeenNthCalledWith(2, 'draft-recovered');
    if (granted) {
      expect(backend.backendReleaseDraftEditor).toHaveBeenCalledExactlyOnceWith('draft-current');
      expect(backend.backendReleaseDraftEditor.mock.invocationCallOrder[0])
        .toBeLessThan(backend.backendClaimDraftEditor.mock.invocationCallOrder[1]!);
    } else {
      expect(backend.backendReleaseDraftEditor).not.toHaveBeenCalled();
    }
  });
});
