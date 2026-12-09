// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BackendPlugin } from '@/services/backend';

const basePlugin: BackendPlugin = {
  id: 'satchel-plugin-calendar-sync',
  version: '1.0.0',
  enabled: true,
  api_version: '1',
  capabilities: [],
  event_subscriptions: [],
  ui_slots: [],
  trust: 'verified' as const,
  signature_verified: true,
  manifest_errors: [],
  granted_capabilities: [],
  enforced_capabilities: ['read_threads'],
};

const backend = vi.hoisted(() => ({
  backendListPluginAuditLog: vi.fn(async () => []),
  backendListPluginMetrics: vi.fn(async () => []),
  backendListPlugins: vi.fn(async () => [basePlugin]),
  backendSetPluginEnabled: vi.fn(async () => {}),
  backendSetPluginPermission: vi.fn(),
  backendOpenPluginsFolder: vi.fn(),
}));
const toast = vi.hoisted(() => ({
  info: vi.fn(),
  success: vi.fn(),
  warning: vi.fn(),
  error: vi.fn(),
}));

vi.mock('@/services/backend', () => backend);
vi.mock('@/composables/useToast', () => ({ useToast: () => toast }));

import PluginManager from './PluginManager.vue';

describe('PluginManager capability switches', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('names the capabilities the runtime does not enforce', async () => {
    backend.backendListPlugins.mockResolvedValue([
      {
        ...basePlugin,
        id: 'satchel-plugin-github-integration',
        capabilities: ['read_threads', 'network_access'],
        granted_capabilities: ['read_threads'],
        enforced_capabilities: ['read_threads'],
      },
    ]);

    const wrapper = mount(PluginManager, {  });
    await vi.waitFor(() => {
      expect(wrapper.find('.plugin-card').exists()).toBe(true);
    });

    const text = wrapper.text();
    expect(text).toContain('Not enforced yet: network_access');
    expect(text).not.toContain('Not enforced yet: read_threads');
  });
});

describe('PluginManager on/off switch', () => {
  const integration: BackendPlugin = {
    ...basePlugin,
    id: 'satchel-plugin-github-integration',
  };

  beforeEach(() => {
    vi.clearAllMocks();
  });

  async function renderPlugin() {
    const wrapper = mount(PluginManager, {  });
    await vi.waitFor(() => {
      expect(wrapper.find('.plugin-card .plugin-enabled input').exists()).toBe(true);
    });
    return wrapper;
  }

  it('switches a plugin off once and shows the state the backend reports', async () => {
    backend.backendListPlugins
      .mockResolvedValueOnce([integration])
      .mockResolvedValue([{ ...integration, enabled: false, disabled_by: 'user' }]);
    const wrapper = await renderPlugin();

    await wrapper.find('.plugin-card .plugin-enabled input').setValue(false);
    await vi.waitFor(() => {
      expect(
        (wrapper.find('.plugin-card .plugin-enabled input').element as HTMLInputElement).checked,
      ).toBe(false);
    });

    expect(backend.backendSetPluginEnabled).toHaveBeenCalledTimes(1);
    expect(backend.backendSetPluginEnabled).toHaveBeenCalledWith({
      pluginId: 'satchel-plugin-github-integration',
      enabled: false,
    });
  });

  it('cannot switch on a plugin whose manifest has errors', async () => {
    backend.backendListPlugins.mockResolvedValue([
      { ...integration, enabled: false, manifest_errors: ['unsupported api version'] },
    ]);
    const wrapper = await renderPlugin();

    const input = wrapper.find('.plugin-card .plugin-enabled input');
    expect((input.element as HTMLInputElement).disabled).toBe(true);
    await input.trigger('change');
    expect(backend.backendSetPluginEnabled).not.toHaveBeenCalled();
  });
});
