import Paragraph from '@tiptap/extension-paragraph';
import type { Editor } from '@tiptap/vue-3';

/** Tags a blank line may wrap its `<br>` in and still count as blank. */
const INLINE_WRAPPERS = new Set(['SPAN', 'FONT', 'B', 'STRONG', 'I', 'EM', 'U', 'S', 'STRIKE', 'SMALL', 'BIG', 'SUB', 'SUP']);

/**
 * A block that holds nothing but the `<br>` browsers put into empty lines:
 * `<p><br></p>` from our own drafts, `<div><br></div>` from Gmail, Apple Mail
 * and every other WebKit editor. WebKit's marker for a copied trailing newline
 * is not a blank line.
 */
function isBlankLine(element: HTMLElement): boolean {
  if (element.textContent?.trim()) return false;
  const descendants = element.querySelectorAll('*');
  if (descendants.length === 0) return false;
  let breaks = 0;
  for (const descendant of descendants) {
    if (descendant.tagName === 'BR') {
      if (descendant.classList.contains('Apple-interchange-newline')) return false;
      breaks += 1;
    } else if (!INLINE_WRAPPERS.has(descendant.tagName)) {
      return false;
    }
  }
  return breaks === 1;
}

/** Reads a blank line back as an empty paragraph, not as one holding a hard break. */
export const ComposerParagraph = Paragraph.extend({
  parseHTML() {
    const blankLine = (tag: string) => ({
      tag,
      getAttrs: (element: HTMLElement) => (isBlankLine(element) ? null : false),
      // An empty doc's content is the empty fragment; @tiptap/pm is not a direct dependency.
      getContent: (_node: Node, schema: Editor['schema']) => schema.topNodeType.create().content,
    });
    return [blankLine('p'), blankLine('div'), ...(this.parent?.() ?? [])];
  },
});

type ResolvedContext = Parameters<NonNullable<Editor['options']['editorProps']['clipboardTextParser']>>[1];

/**
 * Pasted plain text, one paragraph per line. ProseMirror's own parser splits on
 * runs of line breaks, which drops every blank line.
 */
export function composerTextSlice(text: string, $context: ResolvedContext) {
  const { schema } = $context.doc.type;
  const marks = $context.marks();
  const lines = text.split(/\r\n?|\n/).map((line) => schema.nodes.paragraph!.create(null, line ? schema.text(line, marks) : null));
  const doc = schema.topNodeType.create(null, lines);
  return doc.slice(0, doc.content.size);
}
