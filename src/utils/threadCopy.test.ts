// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import type { Attachment, Message } from '@/types/mail';
import {
  buildMessagesCopy,
  buildSelectionCopy,
  clipboardFileName,
  copyScopeMessages,
  messageImageCount,
  selectionImageCount,
  summarizeCopyScope,
} from './threadCopy';

const options = {
  labels: { from: 'From', to: 'To', cc: 'Cc', date: 'Date' },
  formatDate: (date: Date) => date.toISOString().slice(0, 10),
};

function attachment(id: string, filename: string, contentType: string, extra: Partial<Attachment> = {}): Attachment {
  return { id, filename, contentType, size: 100, ...extra };
}

function message(id: string, extra: Partial<Message> = {}): Message {
  return {
    id,
    threadId: 'thread-1',
    from: { name: 'Ada Example', email: 'ada@example.test' },
    to: [{ name: 'Bo', email: 'bo@example.test' }],
    subject: 'Plans',
    bodyText: `Body of ${id}`,
    timestamp: '2026-12-01T10:00:00Z',
    isRead: true,
    attachments: [],
    ...extra,
  };
}

const photoMail = message('m-2', {
  timestamp: '2026-12-02T10:00:00Z',
  bodyHtml: [
    '<p>See the plan <img src="cid:plan@x" alt="Floor plan"></p>',
    '<p><img src="https://tracker.example.test/pixel.gif" alt="">',
    '<img src="https://cdn.example.test/logo.png" alt="Logo"></p>',
    '<p>again <img src="cid:plan@x"></p>',
  ].join(''),
  attachments: [
    attachment('a-plan', 'plan.png', 'image/png', { isInline: true, contentId: '<plan@x>' }),
    attachment('a-photo', 'Holiday photo.JPEG', 'image/jpeg'),
    attachment('a-pdf', 'offer.pdf', 'application/pdf'),
    attachment('a-sig', 'smime.p7s', 'application/pkcs7-signature'),
    // The same part attached twice: one picture.
    attachment('a-photo-2', 'Holiday photo.JPEG', 'image/jpeg'),
  ],
});

describe('copy scopes', () => {
  const thread = [
    message('m-1'),
    photoMail,
    message('draft', { isDraft: true, timestamp: '2026-12-03T10:00:00Z' }),
    message('broken', { contentError: 'decrypt', timestamp: '2026-12-04T10:00:00Z' }),
  ];

  it('takes sent messages only: the latest is the newest one anyone received', () => {
    expect(copyScopeMessages(thread, 'conversation').map((entry) => entry.id)).toEqual(['m-1', 'm-2']);
    expect(copyScopeMessages(thread, 'latest').map((entry) => entry.id)).toEqual(['m-2']);
  });

  it('counts each picture once and nothing that is not one', () => {
    expect(messageImageCount(photoMail)).toBe(2);
    expect(summarizeCopyScope(thread, 'conversation')).toMatchObject({ messages: 2, images: 2 });
    expect(summarizeCopyScope(thread, 'latest').last?.id).toBe('m-2');
    expect(summarizeCopyScope([], 'latest')).toEqual({ messages: 0, images: 0, first: null, last: null });
  });
});

describe('copy with images', () => {
  it('points the body at its pictures in order and adds the attached ones after it', () => {
    const payload = buildMessagesCopy('Plans', [message('m-1'), photoMail], 'rich', options);

    expect(payload.images.map((image) => [image.fileName, image.attachmentId])).toEqual([
      ['plan.png', 'a-plan'],
      ['Holiday photo.jpg', 'a-photo'],
    ]);
    const html = payload.html ?? '';
    expect(html).toContain('<h2>Plans</h2>');
    expect(html.match(/satchel-clipboard:0/g)).toHaveLength(2);
    expect(html).toContain('<img src="satchel-clipboard:1" alt="Holiday photo.jpg">');
    // Remote pictures stay behind; a description takes their place.
    expect(html).not.toContain('https://');
    expect(html).toContain('Logo');
    expect(html).toContain('<b>From:</b> Ada Example &lt;ada@example.test&gt;');
    expect(html.split('<hr>')).toHaveLength(2);
    expect(payload.text).toContain('Body of m-1');
    expect(payload.text).toContain('From: Ada Example <ada@example.test>');
  });

  it('keeps a plain-text mail plain and still brings its photos', () => {
    const payload = buildMessagesCopy('Photos', [message('m-3', {
      bodyText: 'Line one\nLine two',
      attachments: [attachment('a-1', 'IMG_1.heic', 'image/heic')],
    })], 'rich', options);
    expect(payload.html).toContain('<p>Line one<br>Line two</p>');
    expect(payload.images).toHaveLength(1);
    expect(payload.images[0]?.fileName).toBe('IMG_1.heic');
  });
});

describe('copy as Markdown', () => {
  it('names each picture by the file that travels beside the text', () => {
    const payload = buildMessagesCopy('Plans', [photoMail], 'markdown', options);

    expect(payload.text).toContain('See the plan ![Floor plan](plan.png)');
    expect(payload.text).toContain('![](Holiday%20photo.jpg)');
    expect(payload.text.startsWith('# Plans')).toBe(true);
    expect(payload.images).toHaveLength(2);
    // HTML that shows the pictures beside text: an app attaches them then.
    expect(payload.html).toContain('satchel-clipboard:0');
    expect(payload.html).toContain('satchel-clipboard:1');
  });

  it('stays words only without pictures', () => {
    const payload = buildMessagesCopy('Plans', [message('m-1')], 'markdown', options);
    expect(payload.html).toBeNull();
    expect(payload.images).toEqual([]);
    expect(payload.text).toContain('Body of m-1');
  });
});

describe('copy as text', () => {
  it('carries no HTML and no pictures', () => {
    const payload = buildMessagesCopy('Plans', [photoMail], 'text', options);
    expect(payload.html).toBeNull();
    expect(payload.images).toEqual([]);
    expect(payload.text).toContain('See the plan Floor plan');
  });
});

describe('copy of a selection', () => {
  const selection = {
    text: 'Look at this and that',
    html: '<p>Look at <img src="blob:app/one" alt="this"> and <img src="data:image/gif;base64,R0lG" alt="that">'
      + '<img src="https://example.test/remote.png" alt="remote"><img src="blob:app/unknown"></p>',
  };
  const origins = (url: string) => (url === 'blob:app/one'
    ? { attachmentId: 'a-9', contentType: 'image/png', filename: 'one.png' }
    : null);

  it('takes the reader-held pictures and leaves the rest', () => {
    expect(selectionImageCount(selection, origins)).toBe(2);

    const rich = buildSelectionCopy(selection, 'rich', origins);
    expect(rich.text).toBe(selection.text);
    expect(rich.images.map((image) => [image.fileName, image.attachmentId, image.url])).toEqual([
      ['one.png', 'a-9', null],
      ['that.gif', null, 'data:image/gif;base64,R0lG'],
    ]);
    expect(rich.images[0]?.preview).toBe('blob:app/one');
    expect(rich.html).toContain('src="satchel-clipboard:0"');
    expect(rich.html).toContain('src="satchel-clipboard:1"');
    expect(rich.html).not.toContain('https://');
    expect(rich.html).not.toContain('blob:');
  });

  it('writes Markdown image references and plain text without them', () => {
    const markdown = buildSelectionCopy(selection, 'markdown', origins);
    expect(markdown.text).toContain('![this](one.png)');
    expect(markdown.text).toContain('![that](that.gif)');
    expect(buildSelectionCopy(selection, 'text', origins)).toEqual({ text: selection.text, html: null, images: [] });
  });
});

describe('clipboard file names', () => {
  it.each([
    ['Plan.PNG', 'image/png', 'Plan.png'],
    ['photo.jpeg', 'image/jpeg', 'photo.jpg'],
    ['../../etc/passwd', 'image/png', 'passwd.png'],
    ['C:\\x\\shot.gif', 'image/gif', 'shot.gif'],
    ['', 'image/webp', 'image-3.webp'],
    ['.hidden', 'image/png', 'hidden.png'],
    ['a<b>:c?.png', 'image/png', 'a_b__c_.png'],
    ['logo', 'application/x-unknown', 'logo.png'],
  ])('%s (%s) → %s, as the backend names it', (requested, type, expected) => {
    expect(clipboardFileName(requested, type, 2)).toBe(expected);
  });
});
