<script setup lang="ts">
import CollectionLoadState from '@/components/ui/CollectionLoadState.vue';
import NavItem from '@/components/ui/NavItem.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import { Rss } from 'lucide';
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { selectMailListView } from '@/router/mailViews';
import { useAccountsStore } from '@/stores/accounts';
import { useFeedsStore } from '@/stores/feeds';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { useListSearchStore } from '@/stores/listSearch';
import { useThreadsStore } from '@/stores/threads';
import { pluginRuntimeAvailable } from '@/composables/pluginRuntime';
import MailboxTree from './MailboxTree.vue';

/**
 * Everything the app offers for picking a mail list: accounts, the mailbox
 * sections and favourite folders, smart folders and feeds.
 *
 * The desktop sidebar renders it in its scroll area; the phone shows the same
 * rows in the mailbox switcher sheet. `navigate` fires on every view pick so
 * the sheet can close — an account is a scope and leaves it open — and
 * `openFoldersPanel` asks the host for the folder browser.
 */
const emit = defineEmits<{
  navigate: [];
  openFoldersPanel: [];
}>();

const SidebarAccounts = defineAsyncComponent(() => import('./SidebarAccounts.vue'));
const PluginSlotHost = defineAsyncComponent(() => import('@/components/plugins/PluginSlotHost.vue'));

const router = useRouter();
const accounts = useAccountsStore();
const threads = useThreadsStore();
const signals = useShellSignalsStore();
const listSearch = useListSearchStore();
const showPlugins = ref(false);
onMounted(() => {
  void pluginRuntimeAvailable().then((enabled) => {
    showPlugins.value = enabled;
  }).catch(() => {});
});

async function retrySmartFolders() {
  const { useSmartFoldersStore } = await import('@/stores/smartFolders');
  await useSmartFoldersStore().load();
}

const feeds = useFeedsStore();
const hasFeeds = computed(() => accounts.accounts.some((account) => account.kind === 'rss'));
const feedsActive = computed(() =>
  router.currentRoute.value.name === 'inbox'
  && threads.workflowFilter === 'all'
  && threads.mailboxFilter.kind === 'section'
  && threads.mailboxFilter.value === 'feeds');

// Unread counts come from the backend; follow the list when new items land.
watch(hasFeeds, (present) => { if (present) void feeds.load(); }, { immediate: true });
let reloadTimer: ReturnType<typeof setTimeout> | null = null;
watch(() => threads.threads, () => {
  if (!hasFeeds.value) return;
  if (reloadTimer) clearTimeout(reloadTimer);
  reloadTimer = setTimeout(() => { reloadTimer = null; void feeds.load(); }, 400);
});
onBeforeUnmount(() => { if (reloadTimer) clearTimeout(reloadTimer); });

/** `null` is every feed; an id narrows the list to that feed. */
function openFeeds(id: string | null) {
  listSearch.clear();
  emit('navigate');
  selectMailListView('feeds', { account: id ?? '' });
  void router.push({ name: 'inbox' });
}

/**
 * A smart folder is a saved search: it opens as the list search over all
 * mail, the same backend search with its operator syntax (`from:`,
 * `has:attachment`, …) that `parse_search_query` understands.
 */
function openSmartFolder(query: string) {
  emit('navigate');
  listSearch.open(query, 'all');
  void router.push({ name: 'inbox' });
}
</script>

<template>
  <SidebarAccounts />
  <nav class="px-3">
    <MailboxTree @open-folders-panel="emit('openFoldersPanel')" @navigate="emit('navigate')" />
    <PluginSlotHost v-if="showPlugins" slot-name="sidebar_section" />
  </nav>
  <!-- Smart folders (saved searches) -->
  <nav v-if="signals.smartFolderItems.length > 0 || signals.smartFoldersLoadFailed" class="grid gap-0.5 px-3 pb-2 pt-5" :aria-busy="signals.smartFoldersLoading">
    <span class="text-2xs font-semibold text-tertiary px-3 mb-1">{{ $t('nav.smartFolders') }}</span>
    <CollectionLoadState
      :loading="signals.smartFoldersLoading"
      :failed="signals.smartFoldersLoadFailed"
      :has-content="signals.smartFolderItems.length > 0"
      :error-label="$t('settings.smartFolders.loadFailed')"
      @retry="retrySmartFolders()"
    />
    <NavItem
      v-for="folder in signals.smartFolderItems"
      :key="folder.id"
      :label="folder.name"
      @click="openSmartFolder(folder.query)"
    >
      <template #icon>
        <span class="text-base leading-none">{{ folder.icon || '🔍' }}</span>
      </template>
    </NavItem>
  </nav>

  <!-- Feeds: subscriptions triaged like mail, but kept out of the Inbox by default -->
  <nav v-if="feeds.items.length" class="grid gap-0.5 px-3 pb-2 pt-5" :aria-label="$t('nav.folders.feeds')">
    <span class="text-2xs font-semibold text-tertiary px-3 mb-1">{{ $t('nav.folders.feeds') }}</span>
    <NavItem
      :label="$t('feeds.nav.all')"
      :active="feedsActive && !accounts.activeAccountId"
      :count="feeds.unreadTotal"
      @click="openFeeds(null)"
    >
      <template #icon><AppIcon :icon="Rss" /></template>
    </NavItem>
    <NavItem
      v-for="feed in feeds.items"
      :key="feed.id"
      :label="feed.display_name"
      :active="feedsActive && accounts.activeAccountId === feed.id"
      :count="feed.unread_count"
      @click="openFeeds(feed.id)"
    >
      <template #icon><span class="source-orb" :style="{ background: feed.color ?? undefined }" /></template>
    </NavItem>
  </nav>
</template>

<style scoped>
.source-orb{display:block;width:10px;height:10px;border-radius:50%;box-shadow:0 0 0 4px color-mix(in srgb,currentColor 10%,transparent)}
</style>
