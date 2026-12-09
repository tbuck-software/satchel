import { describe, expect, it } from 'vitest';
import { archiveEntryPreviewKind, attachmentPreviewKind, imageMimeForName } from './attachmentPreview';

describe('attachmentPreviewKind', () => {
  it.each([
    ['image/png', 'a.png', 'image'],
    ['application/pdf', 'a.pdf', 'pdf'],
    ['text/plain; charset=utf-8', 'a.txt', 'text'],
    ['application/json', 'swagger.json', 'text'],
    ['message/rfc822', 'fwd.eml', 'message'],
    ['application/x-zip-compressed', 'swaggerv2.zip', 'archive'],
    ['application/zip', 'bundle.zip', 'archive'],
    ['application/octet-stream', 'bundle.ZIP', 'archive'],
    ['', 'notes.md', 'text'],
  ])('%s %s is %s', (mime, name, kind) => {
    expect(attachmentPreviewKind(mime, name)).toBe(kind);
  });

  it('has nothing to show for office files, disk images and programs', () => {
    expect(attachmentPreviewKind('application/vnd.openxmlformats-officedocument.wordprocessingml.document', 'a.docx')).toBeNull();
    expect(attachmentPreviewKind('application/octet-stream', 'setup.dmg')).toBeNull();
    expect(attachmentPreviewKind('application/x-msdownload', 'setup.exe')).toBeNull();
    expect(attachmentPreviewKind('application/x-7z-compressed', 'a.7z')).toBeNull();
  });

  it('lets a specific type win over the extension', () => {
    expect(attachmentPreviewKind('application/x-msdownload', 'invoice.pdf')).toBeNull();
  });
});

describe('archive entries', () => {
  it('opens images, PDFs and text, nothing nested', () => {
    expect(archiveEntryPreviewKind('docs/swagger.yaml')).toBe('text');
    expect(archiveEntryPreviewKind('img/logo.svg')).toBe('image');
    expect(archiveEntryPreviewKind('a.pdf')).toBe('pdf');
    expect(archiveEntryPreviewKind('inner.zip')).toBeNull();
    expect(archiveEntryPreviewKind('fwd.eml')).toBeNull();
    expect(archiveEntryPreviewKind('rechnung.pdf.exe')).toBeNull();
    expect(archiveEntryPreviewKind('folder.pdf/README')).toBeNull();
  });

  it('names the image type the blob needs', () => {
    expect(imageMimeForName('a/b/logo.SVG')).toBe('image/svg+xml');
    expect(imageMimeForName('photo.jpeg')).toBe('image/jpeg');
  });
});
