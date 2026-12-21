// @vitest-environment jsdom
import { mount, type VueWrapper } from '@vue/test-utils';
import { afterEach, describe, expect, it } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { useUiStore } from '@/stores/ui';
import ThreadToolbar from './ThreadToolbar.vue';

const wrappers: VueWrapper[] = [];

afterEach(() => {
  while (wrappers.length > 0) wrappers.pop()?.unmount();
});

function render(overrides: Record<string, unknown> = {}) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const wrapper = mount(ThreadToolbar, {
    props: {
      threadId: 'thread-1',
      subject: 'Betreff',
      canReply: false,
      ...overrides,
    },
    attachTo: document.body,
    global: { plugins: [pinia], stubs: { PluginSlotHost: true, Teleport: true } },
  });
  wrappers.push(wrapper);
  return wrapper;
}

/** Lets the menu place itself and move focus, which happens a tick after opening. */
async function settle() {
  for (let index = 0; index < 4; index += 1) await nextTick();
}

function labelOf(item: ReturnType<VueWrapper['find']>) {
  const label = item.find('.menu-item__label');
  return (label.exists() ? label.text() : item.attributes('aria-label') ?? '').replace(/\s+/g, ' ').trim();
}

/** Rows by their accessible name: the exact label, else the first one it begins. */
function findRow(rows: ReturnType<VueWrapper['findAll']>, name: string) {
  return rows.find((item) => labelOf(item) === name) ?? rows.find((item) => labelOf(item).startsWith(name));
}

/** Menu rows by their accessible name: role and visible label, nothing else. */
function menuItem(wrapper: VueWrapper, name: string) {
  return findRow(wrapper.findAll('[role="menuitem"]'), name);
}

async function openFlyout(wrapper: VueWrapper, name: string) {
  const opener = menuItem(wrapper, name);
  expect(opener, `no menu item named ${name}`).toBeTruthy();
  await opener!.trigger('click');
  await settle();
  return wrapper.get('.context-menu--nested');
}

const summary = (messages: number, images: number) => ({
  messages,
  images,
  first: messages ? { from: { name: 'Ada', email: 'ada@example.test' }, timestamp: '2026-12-01T10:00:00Z' } : null,
  last: messages ? { from: { name: 'Ada', email: 'ada@example.test' }, timestamp: '2026-12-02T10:00:00Z' } : null,
});

async function openMenu(wrapper: VueWrapper) {
  const trigger = wrapper.get('button[title="More actions"]');
  (trigger.element as HTMLElement).focus();
  await trigger.trigger('click');
}

describe('thread toolbar filing actions', () => {
  it('keeps pinning and set-aside in the three-dot menu instead of direct buttons', async () => {
    const wrapper = render();

    expect(wrapper.find('button[title="Pin"]').exists()).toBe(false);
    expect(wrapper.find('button[title="Set aside"]').exists()).toBe(false);

    await openMenu(wrapper);
    await menuItem(wrapper, 'Pin')!.trigger('click');
    await openMenu(wrapper);
    await menuItem(wrapper, 'Set aside')!.trigger('click');

    expect(wrapper.emitted('togglePin')).toHaveLength(1);
    expect(wrapper.emitted('setAside')).toHaveLength(1);
    expect(wrapper.text()).not.toContain('Star');
    expect(wrapper.text()).not.toContain('Favourite');
  });

  it('uses inverse labels in the menu for pinned and set-aside threads', async () => {
    const wrapper = render({ isStarred: true, isAside: true });

    await openMenu(wrapper);
    expect(wrapper.text()).toContain('Unpin');
    expect(wrapper.text()).toContain('Back to the inbox');
  });

  it('names the selection targeted by primary and destructive actions', async () => {
    const wrapper = render({ selectionCount: 3 });
    expect(wrapper.get('.thread-toolbar__done').text()).toBe('Done (3)');
    expect(wrapper.find('button[aria-label="Delete (3)"]').exists()).toBe(true);
    await wrapper.get('.thread-toolbar__done').trigger('click');
    expect(wrapper.emitted('archive')).toHaveLength(1);
  });

  it('turns the primary action into its inverse on a done thread', async () => {
    const open = render();
    await open.get('.thread-toolbar__done').trigger('click');
    expect(open.get('.thread-toolbar__done').text()).toContain('Done');
    expect(open.emitted('archive')).toHaveLength(1);

    const done = render({ isDone: true });
    const primary = done.get('.thread-toolbar__done');
    expect(primary.text()).toContain('Move to inbox');
    await primary.trigger('click');
    expect(done.emitted('moveToInbox')).toHaveLength(1);
    expect(done.emitted('archive')).toBeUndefined();
  });

  it('leaves Send again out of a thread we never wrote in', async () => {
    const wrapper = render({ canReply: true, canResend: false });
    await openMenu(wrapper);
    await openFlyout(wrapper, 'More');
    expect(menuItem(wrapper, 'Send again')).toBeFalsy();
    expect(menuItem(wrapper, 'Forward')).toBeTruthy();
  });

  it('leaves Reply to the reader (foot or draft card) and the menu when it has one', async () => {
    const plain = render({ canReply: true });
    expect(plain.find('.thread-toolbar button[title^="Reply"]').exists()).toBe(true);

    const docked = render({ canReply: true, replyInReader: true });
    expect(docked.find('.thread-toolbar button[title^="Reply"]').exists()).toBe(false);
    await openMenu(docked);
    await openFlyout(docked, 'More');
    const item = menuItem(docked, 'Reply');
    expect(item, 'no Reply in the menu').toBeTruthy();
    await item!.trigger('click');
    expect(docked.emitted('reply')).toHaveLength(1);
  });
});

/*
 * UI-14 moved 33 hand-rolled rows onto MenuItem. Every action has to still be
 * reachable by role and name, and still fire its own event — this is the net
 * under that rewrite.
 */
describe('thread toolbar menu actions', () => {
  const direct: Array<[string, string, unknown[]]> = [
    ['Mark as read', 'toggleRead', []],
    ['Add as task', 'addTask', []],
    // One picker for folders and topics; Move and Add to topic are gone.
    ['File…', 'fileTo', []],
  ];

  /* Variant A: what a reader does to this conversation, then four flyouts. */
  it('keeps the top level short and grouped', async () => {
    const wrapper = render({ canReply: true, isUnread: true, attachmentCount: 2 });

    await openMenu(wrapper);
    const top = wrapper.get('.context-menu').findAll('[role="menuitem"]').map(labelOf);
    expect(top).toEqual(['File…', 'Mark as read', 'Pin', 'Set aside', 'Add as task', 'Copy', 'Print & export', 'Sender', 'More']);
    expect(wrapper.get('.context-menu').findAll('[role="separator"]')).toHaveLength(2);
    expect(wrapper.get('.context-menu').findAll('.menu-item--lg')).toHaveLength(top.length);
  });

  it.each(direct)('"%s" fires %s', async (name, event, payload) => {
    const wrapper = render({ canReply: true, isUnread: true, attachmentCount: 2 });

    await openMenu(wrapper);
    const item = menuItem(wrapper, name);
    expect(item, `no menu item named ${name}`).toBeTruthy();
    await item!.trigger('click');

    expect(wrapper.emitted(event)).toEqual([payload]);
  });

  const nested: Array<[string, string, string, unknown[]]> = [
    ['More', 'Reply', 'reply', []],
    ['More', 'Send again', 'resend', []],
    ['More', 'Forward', 'forward', []],
    ['More', 'Mute', 'toggleMuted', []],
    ['More', 'Change assignee', 'organize', ['assignee']],
    ['More', 'Change sharing', 'organize', ['sharing']],
    ['More', 'All actions', 'allActions', []],
    ['Sender', 'Clean up', 'sweep', []],
    ['Sender', 'This address', 'block', ['address']],
    ['Sender', 'Whole domain', 'block', ['domain']],
    ['Sender', 'Mark as spam', 'spam', []],
    ['Print & export', 'Latest email only', 'print', ['latest']],
    ['Print & export', 'Whole conversation', 'print', ['conversation']],
    ['Print & export', 'Save all attachments (2)', 'saveAttachments', []],
    ['Print & export', 'Latest email', 'export', ['eml']],
    ['Print & export', 'Conversation as Markdown', 'export', ['markdown']],
    ['Copy', 'Whole conversation', 'copy', ['conversation', 'rich']],
    ['Copy', 'Latest email', 'copy', ['latest', 'rich']],
    ['Copy', 'Copy link', 'copyLink', []],
  ];

  it('holds the opener of a flyout weakly', async () => {
    const wrapper = render();

    await openMenu(wrapper);
    await menuItem(wrapper, 'Print & export')!.trigger('click');
    await settle();

    expect(wrapper.findAllComponents({ name: 'ContextMenu' }).at(-1)!.props('returnTo')).toBeInstanceOf(WeakRef);
  });

  it('offers no tag editing and no separate Move flyout', async () => {
    const wrapper = render();

    await openMenu(wrapper);
    expect(menuItem(wrapper, 'Move')).toBeUndefined();
    expect(menuItem(wrapper, 'Organise')).toBeUndefined();
    await openFlyout(wrapper, 'More');
    expect(wrapper.text()).not.toContain('tags');
  });

  it.each(nested)('"%s › %s" fires %s', async (parent, name, event, payload) => {
    const wrapper = render({
      canReply: true,
      attachmentCount: 2,
      copyConversation: summary(3, 2),
      copyLatest: summary(1, 1),
    });

    await openMenu(wrapper);
    const opener = menuItem(wrapper, parent);
    expect(opener, `no menu item named ${parent}`).toBeTruthy();
    expect(opener!.attributes('aria-haspopup')).toBe('menu');
    await opener!.trigger('click');
    expect(opener!.attributes('aria-expanded')).toBe('true');

    const submenu = wrapper.get('.context-menu--nested');
    const item = findRow(submenu.findAll('[role="menuitem"]'), name);
    expect(item, `no submenu item named ${name}`).toBeTruthy();
    await item!.trigger('click');

    expect(wrapper.emitted(event)).toEqual([payload]);
  });

});

describe('thread toolbar copy flyout', () => {
  function renderCopy(overrides: Record<string, unknown> = {}) {
    return render({ copyConversation: summary(3, 4), copyLatest: summary(1, 2), ...overrides });
  }

  it('says what each scope takes, pictures included', async () => {
    const wrapper = renderCopy();
    await openMenu(wrapper);
    const flyout = await openFlyout(wrapper, 'Copy');

    const descriptions = flyout.findAll('.menu-item__description').map((entry) => entry.text());
    expect(descriptions[0]).toMatch(/^3 emails since .+ · 4 images$/);
    expect(descriptions[1]).toMatch(/^Ada · .+ · 2 images$/);
    expect(flyout.findAll('.scope-glyph__bar--full')).toHaveLength(3 + 1);
    expect(wrapper.emitted('copyMenu')).toHaveLength(1);
  });

  it('offers the selection when the mail has one, and drops pictures from Text only', async () => {
    const wrapper = renderCopy({ copySelection: { excerpt: 'Hello there', images: 1 }, copyFormat: 'text' });
    await openMenu(wrapper);
    const flyout = await openFlyout(wrapper, 'Copy');

    const selection = findRow(flyout.findAll('[role="menuitem"]'), 'Selection');
    expect(selection, 'no Selection row').toBeTruthy();
    expect(selection!.find('.menu-item__description').text()).toBe('“Hello there”');
    await selection!.trigger('click');
    expect(wrapper.emitted('copy')).toEqual([['selection', 'text']]);
  });

  it('names one email as this email', async () => {
    const wrapper = render({ copyConversation: summary(1, 0), copyLatest: summary(1, 0) });
    await openMenu(wrapper);
    const flyout = await openFlyout(wrapper, 'Copy');
    const labels = flyout.findAll('[role="menuitem"]').map(labelOf);
    expect(labels.some((label) => label.startsWith('Whole conversation'))).toBe(false);
    expect(labels.some((label) => label.startsWith('This email'))).toBe(true);
  });

  it('switches the format without closing the menu', async () => {
    const wrapper = renderCopy();
    await openMenu(wrapper);
    const flyout = await openFlyout(wrapper, 'Copy');

    const markdown = flyout.findAll('[role="menuitemradio"]').find((entry) => entry.text() === 'Markdown')!;
    expect(flyout.find('[role="menuitemradio"][aria-checked="true"]').text()).toBe('With images');
    await markdown.trigger('click');
    expect(wrapper.emitted('copyFormat')).toEqual([['markdown']]);
    expect(wrapper.find('.context-menu--nested').exists()).toBe(true);
  });

  it('opens on the first scope, with the format one step up and ← / → across it', async () => {
    const wrapper = renderCopy();
    await openMenu(wrapper);
    await settle();
    const copy = menuItem(wrapper, 'Copy')!;
    (copy.element as HTMLElement).focus();
    await wrapper.get('.context-menu').trigger('keydown', { key: 'ArrowRight' });
    await settle();
    expect(document.activeElement?.textContent).toContain('Whole conversation');

    const nested = wrapper.get('.context-menu--nested');
    await nested.trigger('keydown', { key: 'ArrowUp' });
    expect(document.activeElement?.textContent).toBe('Text only');
    (document.activeElement as HTMLElement).dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
    await settle();
    expect(document.activeElement?.textContent).toBe('Markdown');
    expect(wrapper.find('.context-menu--nested').exists()).toBe(true);
  });
});

describe('thread toolbar menu keyboard', () => {
  it('moves focus into the menu and walks it with the arrow keys', async () => {
    const wrapper = render({ canReply: true });

    await openMenu(wrapper);
    await settle();
    expect(document.activeElement?.textContent).toContain('File…');

    await wrapper.get('.context-menu').trigger('keydown', { key: 'ArrowDown' });
    expect(document.activeElement?.textContent).toContain('Mark as');
  });

  it('opens a flyout with the right arrow and focuses its first item', async () => {
    const wrapper = render();

    await openMenu(wrapper);
    await settle();
    const print = menuItem(wrapper, 'Print & export')!;
    (print.element as HTMLElement).focus();
    await wrapper.get('.context-menu').trigger('keydown', { key: 'ArrowRight' });
    await settle();

    expect(print.attributes('aria-expanded')).toBe('true');
    expect(document.activeElement?.textContent).toContain('Latest email only');

    await wrapper.get('.context-menu--nested').trigger('keydown', { key: 'ArrowLeft' });
    await settle();
    expect(wrapper.find('.context-menu--nested').exists()).toBe(false);
    expect(document.activeElement).toBe(print.element);
  });

  /** Escape used to close the menu and then reach the global handler, which went back. */
  it('closes on Escape without letting the key reach the window', async () => {
    const wrapper = render();
    let reachedWindow = false;
    const listener = () => { reachedWindow = true; };
    window.addEventListener('keydown', listener);

    await openMenu(wrapper);
    await settle();
    await wrapper.get('.context-menu').trigger('keydown', { key: 'Escape' });
    window.removeEventListener('keydown', listener);
    await settle();

    expect(reachedWindow).toBe(false);
    expect(wrapper.find('.context-menu').exists()).toBe(false);
    expect(document.activeElement).toBe(wrapper.get('button[title="More actions"]').element);
  });

  /** Registered, so the global handler sees a covered page and Back closes the menu. */
  it('counts as an overlay while open', async () => {
    const wrapper = render();
    const ui = useUiStore();

    await openMenu(wrapper);
    expect(ui.modalOpen).toBe(true);

    expect(ui.dismissTopmostOverlay()).toBe(true);
    await settle();
    expect(ui.modalOpen).toBe(false);
    expect(wrapper.find('.context-menu').exists()).toBe(false);
  });
});

describe('thread toolbar icon buttons', () => {
  /* Clock and bin say little on their own; the tooltip has to say both what
     the button does and which key does the same. */
  it('name the action and its key in the tooltip', () => {
    const wrapper = render({ showBack: true, position: 2, total: 5 });

    const titles = wrapper
      .findAll('.icon-button')
      .map((button) => button.attributes('title'))
      .filter((title) => title !== 'More actions');

    expect(titles).toEqual([
      'Back · h',
      'Snooze · s',
      'Delete · #',
      'Previous conversation · k',
      'Next conversation · j',
    ]);
  });
});
