// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { backendRecordFrontendDiagnostic } from '@/services/backend/misc';
import { installInteractionDiagnostics, recordFrontendDiagnostic } from './diagnostics';
vi.mock('@/services/backend/misc', () => ({ backendRecordFrontendDiagnostic: vi.fn(async () => {}) }));
it('scans the DOM only for message lifecycle events', () => {
  const count = vi.spyOn(document, 'getElementsByTagName');
  const query = vi.spyOn(document, 'querySelectorAll');
  recordFrontendDiagnostic('threads.selection', 'j');
  recordFrontendDiagnostic('ui.click', 'row');
  expect(count).not.toHaveBeenCalled();
  expect(query).not.toHaveBeenCalled();
  recordFrontendDiagnostic('messages.loaded', 'thread');
  expect(count).toHaveBeenCalledTimes(2);
  expect(query).toHaveBeenCalledTimes(1);
  vi.restoreAllMocks();
});

it('logs clicks by diagnostic id or kind, never by visible text or inside mail', () => {
  installInteractionDiagnostics();
  const sent = vi.mocked(backendRecordFrontendDiagnostic);
  sent.mockClear();
  document.body.innerHTML = `
    <button id="plain" aria-label="Reset password for tok-123">Reset</button>
    <button id="tagged" data-diagnostic-id="toolbar.archive" title="Archive Alice">Archive</button>
    <div class="satchel-email-hotspots"><a id="link" role="link" aria-label="https://x.test/login?token=secret">link</a></div>
    <div role="listbox"><div role="option" id="row"><button id="rowbtn">Sender Name</button></div></div>`;
  for (const id of ['plain', 'tagged', 'link', 'rowbtn']) {
    document.getElementById(id)!.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  }
  const details = sent.mock.calls.map(([payload]) => payload.detail);
  expect(details).toEqual(['kind=button', 'id=toolbar.archive']);
  expect(JSON.stringify(sent.mock.calls)).not.toMatch(/secret|tok-123|Alice|Sender/);
});
