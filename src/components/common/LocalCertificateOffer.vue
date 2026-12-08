<script setup lang="ts">
/**
 * The certificate a mail server on this computer presented, and the one step
 * that accepts it. Shown where a connection attempt just failed, so the person
 * sees the fingerprint before anything is trusted.
 */
import { useI18n } from 'vue-i18n';
import AppBanner from '@/components/ui/AppBanner.vue';
import AppButton from '@/components/ui/AppButton.vue';
import type { CertificateRejection } from '@/utils/certificateRejection';
import { localCertificateDetail } from '@/utils/commandCertificate';

defineProps<{ rejection: CertificateRejection; busy?: boolean }>();
defineEmits<{ trust: [] }>();
const { t } = useI18n();
</script>

<template>
  <AppBanner
    variant="card"
    tone="warning"
    :title="rejection.reason === 'pinChanged' ? t('certificates.local.changedTitle') : t('certificates.local.title')"
    :detail="localCertificateDetail(rejection)"
    data-testid="local-certificate-offer"
  >
    <span class="local-certificate__facts">
      <span>{{ t('certificates.local.port', { host: rejection.host, port: rejection.port }) }}</span>
      <span>{{ t('certificates.dialog.fingerprint') }}</span>
      <code class="local-certificate__fingerprint">{{ rejection.fingerprint }}</code>
    </span>
    <template #actions>
      <AppButton size="sm" :disabled="busy" data-testid="local-certificate-trust" @click="$emit('trust')">
        {{ t('certificates.local.trustNow') }}
      </AppButton>
    </template>
  </AppBanner>
</template>

<style scoped>
.local-certificate__facts {
  display: grid;
  gap: var(--space-2xs);
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
}

.local-certificate__fingerprint {
  font-family: var(--font-mono);
  overflow-wrap: anywhere;
  user-select: text;
}
</style>
