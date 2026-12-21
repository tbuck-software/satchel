<script setup lang="ts">
import { composerNestedDialogOpen } from '@/composables/composerChords';
import { useComposerPendingEdit } from '@/composables/composerPendingEdits';
import { escapeHtml } from '@/utils/html';
import AppButton from '@/components/ui/AppButton.vue';
import AppIcon from '@/components/ui/AppIcon.vue';
import CardButton from '@/components/ui/CardButton.vue';
import IconButton from '@/components/ui/IconButton.vue';
import { BetweenHorizontalEnd, BetweenHorizontalStart, BetweenVerticalEnd, BetweenVerticalStart, Bold, Italic, LetterA, Link as LinkIcon, List, ListOrdered, PanelTop, Paperclip, RotateCcw, Strikethrough, Table, TextAlignCenter, TextQuote, TextAlignEnd, TextAlignStart, Trash2 } from 'lucide';
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { Editor, EditorContent, Mark, mergeAttributes } from '@tiptap/vue-3';
import { BubbleMenu } from '@tiptap/vue-3/menus';
import StarterKit from '@tiptap/starter-kit';
import Link from '@tiptap/extension-link';
import Placeholder from '@tiptap/extension-placeholder';
import {
  declarationValue,
  fontElementStyle,
  keepTextDeclarations,
  withDeclaration,
} from '@/utils/inlineTextStyle';
import type { InlineImagePayload } from '@/types/composer';
import { bytesToBase64 } from '@/utils/base64';
import { readClipboardText } from '@/services/clipboard';
import { useDismissable } from '@/composables/useDismissable';
import ModalShell from '@/components/ui/ModalShell.vue';
import { composerHtmlFromText, isComposerHistoryIntro } from '@/utils/composerHistory';
import {
  composerTableExtensions,
  insertMailTable,
  tableAtSelection,
  tableShortcuts,
} from '@/utils/composerTable';
import { composerMailHtml } from '@/utils/composerMailHtml';
import { ComposerParagraph, composerTextSlice } from '@/utils/composerParagraph';
import { ComposerImage, IMAGE_WIDTHS, parseImageAlignment, type ImageAlignment } from '@/utils/composerImage';
import { ariaKeyshortcuts, bindingKeycaps, formatBinding } from '@/config/keybindings';
import type { ShortcutHint } from '@/types/shortcuts';
import TouchFormatBar from '@/components/mail/TouchFormatBar.vue';
import { useTouchFormatBar } from '@/mobile/writingChrome';

const { t } = useI18n();
const trackEdit = useComposerPendingEdit();

/** Inline elements that carry text styling in real mail signatures. */
const STYLED_INLINE_TAGS = ['span', 'strong', 'b', 'em', 'i', 'u', 's', 'a', 'font'];

/**
 * Carries colour, font and size through the editor.
 *
 * Without it the schema knows the bold in `<strong style="color:#48c725">` and
 * nothing else, so an adopted signature comes out in plain body text. The mark
 * renders as a span, which means the styling survives a round trip even when
 * the element it arrived on is not one the schema keeps.
 */
const InlineTextStyle = Mark.create({
  name: 'inlineTextStyle',

  addAttributes() {
    return {
      style: {
        default: null,
        parseHTML: (element: HTMLElement) => keepTextDeclarations(element.getAttribute('style')),
        renderHTML: (attributes: Record<string, unknown>) =>
          attributes.style ? { style: attributes.style as string } : {},
      },
    };
  },

  parseHTML() {
    return [
      ...STYLED_INLINE_TAGS.map((tag) => ({
        tag: `${tag}[style]`,
        getAttrs: (element: HTMLElement) => {
          const style = keepTextDeclarations(element.getAttribute('style'));
          return style ? { style } : false;
        },
      })),
      {
        // Pre-CSS mail still styles text with attributes.
        tag: 'font[color], font[face]',
        getAttrs: (element: HTMLElement) => {
          const style = fontElementStyle(
            element.getAttribute('color'),
            element.getAttribute('face'),
          );
          return style ? { style } : false;
        },
      },
    ];
  },

  renderHTML({ HTMLAttributes }) {
    return ['span', mergeAttributes(HTMLAttributes), 0];
  },
});

const props = withDefaults(
  defineProps<{
    /** Plain-text body — kept in sync with HTML for plain-text Compose pipelines. */
    modelValue: string;
    /** Initial HTML — used when restoring drafts that have body_html. */
    html?: string | null;
    placeholder?: string;
    minHeight?: string;
    disabled?: boolean;
    autofocus?: boolean;
    focusPosition?: 'start' | 'end';
  }>(),
  {
    html: null,
    minHeight: '240px',
    disabled: false,
    autofocus: false,
    focusPosition: 'end',
  },
);

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void;
  (e: 'update:html', value: string): void;
  (e: 'paste-files', files: File[]): void;
  (e: 'inline-image-added', image: InlineImagePayload): void;
  (e: 'image-to-attachment', image: InlineImagePayload): void;
  (e: 'submit'): void;
}>();

const editor = shallowRef<Editor | null>(null);
/**
 * The HTML this editor last emitted. The parent hands it straight back through
 * `html`; recognising the echo saves serialising the whole document a second
 * time per keystroke. `null` whenever the content was replaced without an emit.
 */
let lastEmittedHtml: string | null = null;
const showLinkDialog = ref(false);
const linkUrl = ref('');
const linkText = ref('');
const colorPickerOpen = ref(false);
const tableToolbarRef = ref<HTMLElement | null>(null);
const tableToolbarFocused = ref(false);
const editorFocused = ref(false);
const { touch: touchInput, shown: formatBarShown } = useTouchFormatBar(editorFocused, () => props.disabled);

/**
 * How close the caret may come to the edges before ProseMirror scrolls. On a
 * touch device the format bar lies over the bottom edge of whatever scrolls
 * the editor, so the caret keeps a bar's height and some air clear of it.
 */
const TOUCH_SCROLL_MARGIN = { top: 5, right: 5, bottom: 72, left: 5 };

// Back and Escape close the link dialog before they close the composer.
useDismissable(() => showLinkDialog.value, () => { showLinkDialog.value = false; });
// …and leave the table toolbar for the cell they came from.
useDismissable(() => tableToolbarFocused.value, () => focusEditor());

editor.value = new Editor({
  content: props.html || htmlFromText(props.modelValue),
  extensions: [
    StarterKit.configure({
      heading: { levels: [1, 2, 3] },
      link: false,
      paragraph: false,
    }),
    ComposerParagraph,
    InlineTextStyle,
    Link.configure({
      openOnClick: false,
      autolink: true,
      HTMLAttributes: {
        rel: 'noopener noreferrer',
        target: '_blank',
      },
    }),
    ComposerImage,
    Placeholder.configure({
      placeholder: () => props.placeholder || t('compose.editor.placeholder'),
    }),
    ...composerTableExtensions({ onToolbarRequest: focusTableToolbar }),
  ],
  editorProps: {
    ...(touchInput ? { scrollMargin: TOUCH_SCROLL_MARGIN, scrollThreshold: TOUCH_SCROLL_MARGIN } : {}),
    clipboardTextParser: (text, $context) => composerTextSlice(text, $context),
    handleKeyDown: (view, event) => {
      if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
        event.preventDefault();
        emit('submit');
        return true;
      }
      // Cmd/Ctrl+K is the link dialog here, not the command palette.
      if (isLinkShortcut(event)) {
        event.preventDefault();
        if (!composerNestedDialogOpen(view.dom)) openLinkDialog();
        return true;
      }
      if (isPlainPasteShortcut(event)) {
        // WebKit binds no paste to this chord, so there is no paste event to
        // strip; read the clipboard ourselves.
        event.preventDefault();
        void trackEdit(readClipboardText().then((text) => {
          if (text && !view.isDestroyed) view.pasteText(text);
        }));
        return true;
      }
      return false;
    },
    handlePaste: (_view, event) => {
      const items = Array.from(event.clipboardData?.items ?? []);
      const files = items
        .filter((item) => item.kind === 'file')
        .map((item) => item.getAsFile())
        .filter((file): file is File => file !== null);
      if (files.length > 0) {
        const images = files.filter((file) => file.type.startsWith('image/'));
        const attachments = files.filter((file) => !file.type.startsWith('image/'));
        images.forEach((file) => void trackEdit(insertImageFromFile(file)));
        if (attachments.length) emit('paste-files', attachments);
        return true;
      }
      return false;
    },
    handleDrop: (view, event, _slice, moved) => {
      if (moved) return false;
      const files = Array.from(event.dataTransfer?.files ?? []);
      if (!files.length) return false;
      const images = files.filter((file) => file.type.startsWith('image/'));
      const attachments = files.filter((file) => !file.type.startsWith('image/'));
      const position = view.posAtCoords({ left: event.clientX, top: event.clientY })?.pos;
      images.forEach((file, index) => void trackEdit(
        insertImageFromFile(file, position === undefined ? undefined : position + index),
      ));
      if (attachments.length) emit('paste-files', attachments);
      return true;
    },
  },
  editable: !props.disabled,
  autofocus: props.autofocus ? props.focusPosition : false,
  onUpdate: ({ editor: ed }) => {
    const html = composerMailHtml(ed.getHTML());
    const text = ed.getText();
    lastEmittedHtml = html;
    emit('update:modelValue', text);
    emit('update:html', html);
  },
  // Moving the caret ends the colour decision it was opened for.
  onSelectionUpdate: () => {
    colorPickerOpen.value = false;
  },
  onFocus: () => {
    editorFocused.value = true;
  },
  onBlur: () => {
    editorFocused.value = false;
  },
});

watch(
  () => props.disabled,
  (disabled) => editor.value?.setEditable(!disabled),
);

watch(
  () => props.html,
  (newHtml, oldHtml) => {
    // Only mirror external resets (e.g. template insertion or draft restore) —
    // skip when the change came from us.
    if (!editor.value) return;
    if (newHtml === oldHtml) return;
    if (newHtml !== null && newHtml === lastEmittedHtml) return;
    const current = composerMailHtml(editor.value.getHTML());
    const candidate = newHtml || htmlFromText(props.modelValue);
    if (candidate !== current) {
      editor.value.commands.setContent(candidate, { emitUpdate: false });
      lastEmittedHtml = null;
      if (props.focusPosition === 'start') editor.value.commands.setTextSelection(1);
    }
  },
);

watch(
  () => props.modelValue,
  (next) => {
    if (!editor.value) return;
    // If only plain-text changed externally and editor is empty, seed it.
    if (!props.html && !editor.value.getText() && next) {
      editor.value.commands.setContent(htmlFromText(next), { emitUpdate: false });
      lastEmittedHtml = null;
    }
  },
);

onBeforeUnmount(() => {
  editor.value?.destroy();
  editor.value = null;
});

function htmlFromText(text: string): string {
  return composerHtmlFromText(text);
}

function toggle(action: () => void) {
  action();
  editor.value?.commands.focus();
}

function openLinkDialog() {
  if (!editor.value || props.disabled) return;
  const previous = editor.value.getAttributes('link').href;
  linkUrl.value = previous || 'https://';
  const { from, to } = editor.value.state.selection;
  linkText.value = editor.value.state.doc.textBetween(from, to);
  showLinkDialog.value = true;
}

function applyLink() {
  if (!editor.value) return;
  const url = linkUrl.value.trim();
  if (!url) {
    editor.value.chain().focus().unsetLink().run();
  } else if (linkText.value && editor.value.state.selection.empty) {
    editor.value
      .chain()
      .focus()
      .insertContent(`<a href="${escapeHtml(url)}">${escapeHtml(linkText.value)}</a>`)
      .run();
  } else {
    editor.value.chain().focus().setLink({ href: url }).run();
  }
  showLinkDialog.value = false;
}

function isLinkShortcut(event: KeyboardEvent): boolean {
  return (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && event.key.toLowerCase() === 'k';
}

/** Cmd/Ctrl+Shift+V, and macOS's Option+Shift+Cmd+V ("Paste and Match Style"). */
function isPlainPasteShortcut(event: KeyboardEvent): boolean {
  return event.shiftKey
    && (event.metaKey || event.ctrlKey)
    && (event.code === 'KeyV' || event.key.toLowerCase() === 'v');
}

async function insertImageFromFile(file: File, position?: number) {
  const contentBase64 = bytesToBase64(new Uint8Array(await file.arrayBuffer()));
  const mimeType = file.type || 'image/png';
  const dataUrl = `data:${mimeType};base64,${contentBase64}`;
  const payload = {
    filename: file.name || t('compose.editor.image.fallbackName'),
    mimeType,
    contentBase64,
    dataUrl,
  };
  if (position === undefined) {
    editor.value?.chain().focus().setImage({ src: dataUrl, alt: payload.filename, width: IMAGE_WIDTHS.medium }).run();
  } else {
    editor.value?.chain().focus().insertContentAt(position, {
      type: 'image',
      attrs: { src: dataUrl, alt: payload.filename, width: IMAGE_WIDTHS.medium },
    }).run();
  }
  emit('inline-image-added', payload);
}

const ed = computed(() => editor.value ?? undefined);

function setParagraphStyle(event: Event) {
  const value = (event.target as HTMLSelectElement).value;
  const chain = editor.value?.chain().focus();
  if (!chain) return;
  if (value === 'heading-1') chain.toggleHeading({ level: 1 }).run();
  else if (value === 'heading-2') chain.toggleHeading({ level: 2 }).run();
  else if (value === 'heading-3') chain.toggleHeading({ level: 3 }).run();
  else chain.setParagraph().run();
}

const currentBlockStyle = computed(() => {
  if (ed.value?.isActive('heading', { level: 1 })) return 'heading-1';
  if (ed.value?.isActive('heading', { level: 2 })) return 'heading-2';
  if (ed.value?.isActive('heading', { level: 3 })) return 'heading-3';
  return 'paragraph';
});

/**
 * Text colours, not UI colours: these values travel into the mail and are read
 * on the recipient's background, so they are deliberately literal and do not
 * follow the app theme.
 */
const TEXT_COLORS = computed(() => [
  { value: '#202124', label: t('compose.editor.colors.black') },
  { value: '#5f6368', label: t('compose.editor.colors.gray') },
  { value: '#d93025', label: t('compose.editor.colors.red') },
  { value: '#e8710a', label: t('compose.editor.colors.orange') },
  { value: '#188038', label: t('compose.editor.colors.green') },
  { value: '#1a73e8', label: t('compose.editor.colors.blue') },
  { value: '#8430ce', label: t('compose.editor.colors.purple') },
  { value: '#c2185b', label: t('compose.editor.colors.magenta') },
]);

/** The colour under the caret, or null while the text runs in the default. */
const currentTextColor = computed(() => {
  const style = ed.value?.getAttributes('inlineTextStyle').style as string | undefined;
  return declarationValue(style ?? null, 'color');
});

function applyTextColor(value: string | null) {
  const editorInstance = editor.value;
  if (!editorInstance) return;

  const current = editorInstance.getAttributes('inlineTextStyle').style as string | undefined;
  const style = withDeclaration(current ?? null, 'color', value);
  const chain = editorInstance.chain().focus();

  // Nothing left to carry — drop the mark rather than leave an empty span.
  if (style) chain.setMark('inlineTextStyle', { style });
  else chain.unsetMark('inlineTextStyle');

  chain.run();
  colorPickerOpen.value = false;
}

function shouldShowImageMenu({ editor: menuEditor }: { editor: { isActive: (name: string) => boolean } }) {
  return menuEditor.isActive('image');
}

function shouldShowTextMenu({
  editor: menuEditor,
  from,
  to,
}: {
  editor: { isActive: (name: string) => boolean };
  from: number;
  to: number;
}) {
  // A finger formats from the bar on the keyboard; over a selection the
  // system's own menu (copy, paste, look up) already takes the spot.
  return !touchInput && from !== to && !menuEditor.isActive('image');
}

function setSelectedImageWidth(width: number | null) {
  editor.value?.chain().focus().updateAttributes('image', { width }).run();
}

const selectedImageWidth = computed(() => (ed.value?.getAttributes('image').width as number | null | undefined) ?? null);
const selectedImageAlignment = computed(() => parseImageAlignment(ed.value?.getAttributes('image').alignment as string | undefined));

const IMAGE_SIZE_OPTIONS = computed(() => [
  { width: IMAGE_WIDTHS.small, label: 'S', title: t('compose.editor.image.small', { width: IMAGE_WIDTHS.small }) },
  { width: IMAGE_WIDTHS.medium, label: 'M', title: t('compose.editor.image.medium', { width: IMAGE_WIDTHS.medium }) },
  { width: IMAGE_WIDTHS.large, label: 'L', title: t('compose.editor.image.large', { width: IMAGE_WIDTHS.large }) },
]);

const IMAGE_ALIGN_OPTIONS = computed(() => [
  { value: 'left' as const, icon: TextAlignStart, label: t('compose.editor.image.alignLeft') },
  { value: 'center' as const, icon: TextAlignCenter, label: t('compose.editor.image.alignCenter') },
  { value: 'right' as const, icon: TextAlignEnd, label: t('compose.editor.image.alignRight') },
]);

function setSelectedImageAlignment(alignment: ImageAlignment) {
  editor.value?.chain().focus().updateAttributes('image', { alignment }).run();
}

function dataUrlPayload(src: string, filename: string): InlineImagePayload | null {
  const match = /^data:([^;,]+);base64,(.+)$/s.exec(src);
  if (!match?.[1] || !match[2]) return null;
  return {
    filename: filename || t('compose.editor.image.fallbackName'),
    mimeType: match[1],
    contentBase64: match[2],
    dataUrl: src,
  };
}

function moveSelectedImageToAttachments() {
  if (!editor.value) return;
  const { selection } = editor.value.state;
  const node = (selection as typeof selection & {
    node?: { type: { name: string }; attrs: Record<string, unknown> };
  }).node ?? null;
  if (!node || node.type.name !== 'image') return;
  const payload = dataUrlPayload(
    String(node.attrs.src ?? ''),
    String(node.attrs.title || node.attrs.alt || t('compose.editor.image.fallbackName')),
  );
  if (!payload) return;
  emit('image-to-attachment', payload);
  editor.value.chain().focus().deleteSelection().run();
}

function insertAttachmentImage(image: {
  filename: string;
  mime_type: string;
  content_base64: string;
}) {
  const dataUrl = `data:${image.mime_type};base64,${image.content_base64}`;
  if (!editor.value) return;
  const insertionPosition = editor.value.state.selection.to;
  editor.value
    .chain()
    .focus()
    .setTextSelection(insertionPosition)
    .setImage({ src: dataUrl, alt: image.filename, width: IMAGE_WIDTHS.medium })
    .run();
}

function removeAttachmentImage(image: {
  mime_type: string;
  content_base64: string;
}) {
  if (!editor.value) return;
  const dataUrl = `data:${image.mime_type};base64,${image.content_base64}`;
  const imageRanges: Array<{ from: number; to: number }> = [];
  editor.value.state.doc.descendants((node, position) => {
    if (node.type.name === 'image' && node.attrs.src === dataUrl) {
      imageRanges.push({ from: position, to: position + node.nodeSize });
    }
    return true;
  });
  if (!imageRanges.length) return;
  const chain = editor.value.chain().focus();
  imageRanges.reverse().forEach((range) => chain.deleteRange(range));
  chain.run();
}

function focusEditor() {
  editor.value?.commands.focus();
}

/** Insert ready-made, already escaped HTML at the caret. False when there is no editor to take it. */
function insertHtml(html: string): boolean {
  const current = editor.value;
  if (!current || current.isDestroyed) return false;
  return current.chain().focus().insertContent(html).run();
}

function shortcutHint(binding: string): ShortcutHint {
  return { label: formatBinding(binding), keys: bindingKeycaps(binding), aria: ariaKeyshortcuts(binding) };
}

// The keys of this platform, the same ones the table extension registers.
const tableKeys = tableShortcuts();
const tableHints = {
  insert: shortcutHint(tableKeys.insert),
  focusToolbar: shortcutHint(tableKeys.focusToolbar),
  addRowBefore: shortcutHint(tableKeys.addRowBefore),
  addRowAfter: shortcutHint(tableKeys.addRowAfter),
  addColumnBefore: shortcutHint(tableKeys.addColumnBefore),
  addColumnAfter: shortcutHint(tableKeys.addColumnAfter),
};

function insertTable() {
  if (editor.value) insertMailTable(editor.value);
}

function runTableCommand(command: 'addRowBefore' | 'addRowAfter' | 'addColumnBefore' | 'addColumnAfter'
  | 'deleteRow' | 'deleteColumn' | 'toggleHeaderRow' | 'deleteTable') {
  editor.value?.chain().focus()[command]().run();
}

/** Whether the table under the caret opens with a header row. */
function tableHasHeaderRow(): boolean {
  const ed = editor.value;
  const table = ed && tableAtSelection(ed);
  if (!ed || !table) return false;
  return ed.state.doc.nodeAt(table.pos)?.firstChild?.firstChild?.type.name === 'tableHeader';
}

function shouldShowTableMenu({
  editor: menuEditor,
  view,
  element,
}: {
  editor: { isActive: (name: string) => boolean };
  view: { hasFocus: () => boolean };
  element: HTMLElement;
}) {
  return menuEditor.isActive('table') && (view.hasFocus() || element.contains(document.activeElement));
}

/** The menu hangs under the whole table, not under the caret it would cover. */
function tableMenuReference() {
  const ed = editor.value;
  const table = ed && tableAtSelection(ed);
  if (!ed || !table) return null;
  const dom = ed.view.nodeDOM(table.pos);
  if (!(dom instanceof HTMLElement)) return null;
  return { getBoundingClientRect: () => dom.getBoundingClientRect(), contextElement: dom };
}

/** How long the toolbar shortcut waits for the menu to show, in frames. */
const TOOLBAR_FOCUS_FRAMES = 20;

/**
 * Alt+F10, or the insert keys in a table: from the cell into its toolbar.
 *
 * The menu stays `visibility: hidden` until its BubbleMenu has shown it, and a
 * hidden button refuses focus without a word. Right after an insert or a Tab
 * the keys can arrive first, so the focus is tried once a frame until it lands.
 */
function focusTableToolbar(framesLeft = TOOLBAR_FOCUS_FRAMES) {
  requestAnimationFrame(() => {
    const button = tableToolbarRef.value?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    button?.focus();
    if (button && document.activeElement === button) return;
    if (framesLeft > 1) focusTableToolbar(framesLeft - 1);
  });
}

function onTableToolbarFocusOut(event: FocusEvent) {
  const next = event.relatedTarget as Node | null;
  if (!next || !tableToolbarRef.value?.contains(next)) tableToolbarFocused.value = false;
}

/** Arrows walk the toolbar, as in any `role="toolbar"`; Escape goes back to the cell. */
function onTableToolbarKeydown(event: KeyboardEvent) {
  const buttons = [...(tableToolbarRef.value?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? [])];
  if (buttons.length === 0) return;
  const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
  const last = buttons.length - 1;
  const target = {
    ArrowRight: index >= last ? 0 : index + 1,
    ArrowLeft: index <= 0 ? last : index - 1,
    Home: 0,
    End: last,
  }[event.key];
  if (target === undefined) return;
  event.preventDefault();
  buttons[target]?.focus();
}

function removeQuotedHistory() {
  const ed = editor.value;
  if (!ed) return;
  const ranges: Array<{ from: number; to: number }> = [];
  ed.state.doc.descendants((node, position) => {
    if (node.type.name !== 'blockquote' || !isComposerHistoryIntro(node.firstChild?.textContent ?? '')) return;
    ranges.push({ from: position, to: position + node.nodeSize });
    return false;
  });
  const transaction = ed.chain();
  ranges.reverse().forEach((range) => transaction.deleteRange(range));
  transaction.run();
}

defineExpose({ focusEditor, openLinkDialog, insertHtml, insertAttachmentImage, removeAttachmentImage, removeQuotedHistory });
</script>

<template>
  <div class="rt-editor">
    <BubbleMenu
      v-if="ed"
      :editor="ed"
      :options="{ placement: 'top', offset: 8 }"
      :should-show="shouldShowTextMenu"
      class="selection-toolbar"
    >
      <select
        :value="currentBlockStyle"
        :title="$t('compose.editor.blockStyle')"
        @change="setParagraphStyle"
      >
        <option value="paragraph">{{ $t('compose.editor.paragraph') }}</option>
        <option value="heading-1">{{ $t('compose.editor.heading1') }}</option>
        <option value="heading-2">{{ $t('compose.editor.heading2') }}</option>
        <option value="heading-3">{{ $t('compose.editor.heading3') }}</option>
      </select>
      <span class="sep" />
      <IconButton :active="ed.isActive('bold')" :title="$t('compose.editor.bold')" @click="toggle(() => ed?.chain().focus().toggleBold().run())"><AppIcon :icon="Bold" /></IconButton>
      <IconButton :active="ed.isActive('italic')" :title="$t('compose.editor.italic')" @click="toggle(() => ed?.chain().focus().toggleItalic().run())"><AppIcon :icon="Italic" /></IconButton>
      <IconButton :active="ed.isActive('strike')" :title="$t('compose.editor.strike')" @click="toggle(() => ed?.chain().focus().toggleStrike().run())"><AppIcon :icon="Strikethrough" /></IconButton>
      <span class="sep" />
      <IconButton :active="ed.isActive('bulletList')" :title="$t('compose.editor.bulletList')" @click="toggle(() => ed?.chain().focus().toggleBulletList().run())">
        <AppIcon :icon="List" />
      </IconButton>
      <IconButton :active="ed.isActive('orderedList')" :title="$t('compose.editor.orderedList')" @click="toggle(() => ed?.chain().focus().toggleOrderedList().run())">
        <AppIcon :icon="ListOrdered" />
      </IconButton>
      <IconButton :active="ed.isActive('blockquote')" :title="$t('compose.editor.blockquote')" @click="toggle(() => ed?.chain().focus().toggleBlockquote().run())">
        <AppIcon :icon="TextQuote" />
      </IconButton>
      <IconButton :active="ed.isActive('link')" :title="$t('compose.editor.link')" :aria-label="$t('compose.editor.link')" @click="openLinkDialog">
        <AppIcon :icon="LinkIcon" />
      </IconButton>
      <IconButton
        :disabled="ed.isActive('table')"
        :title="$t('compose.editor.table.insert')"
        :shortcut="tableHints.insert"
        data-testid="editor-insert-table"
        @click="insertTable"
      >
        <AppIcon :icon="Table" />
      </IconButton>
      <span class="sep" />
      <div class="color-control">
        <IconButton
          :active="colorPickerOpen || currentTextColor !== null"
          :title="$t('compose.editor.textColor')"
          aria-haspopup="true"
          :aria-expanded="colorPickerOpen"
          @click="colorPickerOpen = !colorPickerOpen"
        >
          <AppIcon :icon="LetterA" />
          <span
            class="color-bar"
            :style="{ background: currentTextColor ?? 'currentColor' }"
            aria-hidden="true"
          />
        </IconButton>

        <div v-if="colorPickerOpen" class="color-panel" role="group" :aria-label="$t('compose.editor.textColor')">
          <div class="color-swatches">
            <CardButton
              v-for="color in TEXT_COLORS"
              :key="color.value"
              class="color-swatch"
              :class="{ chosen: currentTextColor === color.value }"
              :style="{ background: color.value }"
              :title="color.label"
              :aria-label="color.label"
              @click="applyTextColor(color.value)"
            />
          </div>
          <label class="color-custom" :title="$t('compose.editor.customColor')">
            <!-- change, not input: the OS picker streams every drag step, and
                 applying one closes the panel the picker was opened from. -->
            <input
              type="color"
              :value="currentTextColor ?? '#202124'"
              @change="applyTextColor(($event.target as HTMLInputElement).value)"
            />
            {{ $t('compose.editor.customColorLabel') }}
          </label>
          <AppButton variant="ghost" size="sm" class="color-reset" @click="applyTextColor(null)">
            {{ $t('compose.editor.defaultColor') }}
          </AppButton>
        </div>
      </div>
    </BubbleMenu>

    <BubbleMenu
      v-if="ed"
      plugin-key="imageControls"
      :editor="ed"
      :update-delay="0"
      :options="{ placement: 'bottom' }"
      :should-show="shouldShowImageMenu"
      class="image-toolbar"
    >
      <div class="image-control-group" role="group" :aria-label="$t('compose.editor.image.size')">
        <IconButton
          v-for="option in IMAGE_SIZE_OPTIONS"
          :key="option.width"
          :active="selectedImageWidth === option.width"
          :aria-pressed="selectedImageWidth === option.width"
          :title="option.title"
          :aria-label="option.title"
          @click="setSelectedImageWidth(option.width)"
        >
          {{ option.label }}
        </IconButton>
        <IconButton
          :active="selectedImageWidth === null"
          :aria-pressed="selectedImageWidth === null"
          :title="$t('compose.editor.image.original')"
          :aria-label="$t('compose.editor.image.original')"
          @click="setSelectedImageWidth(null)"
        >
          <AppIcon :icon="RotateCcw" />
        </IconButton>
        <span class="image-width-readout" :title="$t('compose.editor.image.widthHint')" data-testid="editor-image-width">
          {{ selectedImageWidth === null ? $t('compose.editor.image.originalShort') : $t('compose.editor.image.widthPx', { width: selectedImageWidth }) }}
        </span>
      </div>
      <span class="image-toolbar-separator" />
      <div class="image-control-group" role="group" :aria-label="$t('compose.editor.image.alignment')">
        <IconButton
          v-for="option in IMAGE_ALIGN_OPTIONS"
          :key="option.value"
          :active="selectedImageAlignment === option.value"
          :aria-pressed="selectedImageAlignment === option.value"
          :title="option.label"
          :aria-label="option.label"
          @click="setSelectedImageAlignment(option.value)"
        >
          <AppIcon :icon="option.icon" />
        </IconButton>
      </div>
      <span class="image-toolbar-separator" />
      <IconButton class="image-as-attachment" :title="$t('compose.editor.image.asAttachment')" :aria-label="$t('compose.editor.image.asAttachment')" @click="moveSelectedImageToAttachments">
        <AppIcon :icon="Paperclip" size="lg" />
      </IconButton>
    </BubbleMenu>

    <BubbleMenu
      v-if="ed"
      plugin-key="tableControls"
      :editor="ed"
      :update-delay="0"
      :options="{ placement: 'bottom-start', offset: 6, flip: true, shift: true }"
      :should-show="shouldShowTableMenu"
      :get-referenced-virtual-element="tableMenuReference"
      class="table-toolbar"
    >
      <div
        ref="tableToolbarRef"
        class="table-toolbar-row"
        role="toolbar"
        :aria-label="$t('compose.editor.table.toolbar')"
        :aria-keyshortcuts="tableHints.focusToolbar.aria"
        data-testid="editor-table-toolbar"
        @focusin="tableToolbarFocused = true"
        @focusout="onTableToolbarFocusOut"
        @keydown="onTableToolbarKeydown"
      >
        <IconButton size="sm" :title="$t('compose.editor.table.addRowBefore')" :shortcut="tableHints.addRowBefore" @click="runTableCommand('addRowBefore')">
          <AppIcon :icon="BetweenHorizontalStart" />
        </IconButton>
        <IconButton size="sm" :title="$t('compose.editor.table.addRowAfter')" :shortcut="tableHints.addRowAfter" @click="runTableCommand('addRowAfter')">
          <AppIcon :icon="BetweenHorizontalEnd" />
        </IconButton>
        <IconButton size="sm" :title="$t('compose.editor.table.addColumnBefore')" :shortcut="tableHints.addColumnBefore" @click="runTableCommand('addColumnBefore')">
          <AppIcon :icon="BetweenVerticalStart" />
        </IconButton>
        <IconButton size="sm" :title="$t('compose.editor.table.addColumnAfter')" :shortcut="tableHints.addColumnAfter" @click="runTableCommand('addColumnAfter')">
          <AppIcon :icon="BetweenVerticalEnd" />
        </IconButton>
        <span class="table-toolbar-separator" />
        <IconButton size="sm" :title="$t('compose.editor.table.deleteRow')" @click="runTableCommand('deleteRow')">
          <AppIcon><rect x="2.5" y="5" width="11" height="6" rx="1" /><path d="m6.5 6.8 3 2.4m0-2.4-3 2.4" /></AppIcon>
        </IconButton>
        <IconButton size="sm" :title="$t('compose.editor.table.deleteColumn')" @click="runTableCommand('deleteColumn')">
          <AppIcon><rect x="5" y="2.5" width="6" height="11" rx="1" /><path d="m6.8 6.5 2.4 3m0-3-2.4 3" /></AppIcon>
        </IconButton>
        <span class="table-toolbar-separator" />
        <IconButton size="sm" :active="tableHasHeaderRow()" :aria-pressed="tableHasHeaderRow()" :title="$t('compose.editor.table.headerRow')" @click="runTableCommand('toggleHeaderRow')">
          <AppIcon :icon="PanelTop" />
        </IconButton>
        <IconButton size="sm" tone="danger" :title="$t('compose.editor.table.deleteTable')" @click="runTableCommand('deleteTable')">
          <AppIcon :icon="Trash2" />
        </IconButton>
      </div>
    </BubbleMenu>

    <EditorContent
      :editor="ed"
      class="content"
      :style="{ minHeight: props.minHeight }"
    />
    <Teleport to="body">
      <TouchFormatBar v-if="ed && formatBarShown" :editor="ed" @link="openLinkDialog">
        <!-- Tools of the host whose bottom bar gives way to this one. -->
        <template v-if="$slots['touch-tools']" #tools><slot name="touch-tools" /></template>
      </TouchFormatBar>
    </Teleport>
    <ModalShell
      v-if="showLinkDialog"
      :label="$t('compose.editor.linkDialog.title')"
      width="420px"
      height="auto"
      @dismiss="showLinkDialog = false"
    >
      <div class="link-panel">
        <h4>{{ $t('compose.editor.linkDialog.title') }}</h4>
        <label>
          <span>URL</span>
          <input v-model="linkUrl" type="url" autofocus />
        </label>
        <label>
          <span>{{ $t('compose.editor.linkDialog.text') }}</span>
          <input v-model="linkText" type="text" :placeholder="$t('compose.editor.linkDialog.textPlaceholder')" />
        </label>
        <div class="link-actions">
          <AppButton class="ghost" @click="showLinkDialog = false" variant="ghost" size="sm">{{ $t('common.cancel') }}</AppButton>
          <AppButton class="primary" @click="applyLink" variant="primary" size="sm">{{ $t('compose.editor.linkDialog.insert') }}</AppButton>
        </div>
      </div>
    </ModalShell>
  </div>
</template>

<style scoped>
.rt-editor {
  display: grid;
  gap: 6px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-surface);
  padding: 6px;
}
.selection-toolbar {
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 5px;
  border: 1px solid color-mix(in srgb, var(--border-color) 82%, white 8%);
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--bg-overlay) 94%, transparent);
  box-shadow: 0 12px 32px rgba(0, 0, 0, 0.38), 0 1px 0 rgba(255, 255, 255, 0.04) inset;
  backdrop-filter: blur(18px) saturate(145%);
  -webkit-backdrop-filter: blur(18px) saturate(145%);
  z-index: 410;
}
.selection-toolbar button,
.selection-toolbar select {
  height: 30px;
  border: 0;
  border-radius: var(--radius-xs);
  background: transparent;
  color: var(--text-secondary);
  font-size: var(--font-size-sm);
  cursor: pointer;
}
.selection-toolbar button {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 30px;
  padding: 0 7px;
}
.selection-toolbar select {
  width: 112px;
  padding: 0 7px;
}
.selection-toolbar button:hover,
.selection-toolbar select:hover,
.selection-toolbar .icon-button--active {
  background: var(--bg-hover);
  color: var(--text-primary);
}
.selection-toolbar .icon-button--active {
  color: var(--text-accent);
}
.selection-toolbar .sep {
  width: 1px;
  height: 18px;
  margin: 0 3px;
  background: var(--border-color);
}
.color-control {
  position: relative;
}
.color-control > button {
  flex-direction: column;
  gap: 1px;
}
/* The swatch under the glyph is the only colour here that is content, not UI. */
.color-bar {
  width: 14px;
  height: 3px;
  border-radius: 2px;
}
.color-panel {
  position: absolute;
  top: calc(100% + 7px);
  right: 0;
  z-index: 1;
  display: grid;
  gap: 6px;
  width: 168px;
  padding: 8px;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-md);
  background: var(--bg-overlay);
  box-shadow: var(--shadow-lg);
}
.color-swatches {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  gap: 6px;
}
.selection-toolbar .color-swatch {
  min-width: 0;
  width: 28px;
  height: 28px;
  padding: 0;
  border: 1px solid color-mix(in srgb, var(--border-color) 70%, transparent);
  border-radius: 50%;
}
.selection-toolbar .color-swatch.chosen {
  box-shadow: 0 0 0 2px var(--bg-overlay), 0 0 0 4px var(--accent-primary);
}
.color-custom {
  display: flex;
  align-items: center;
  gap: 7px;
  color: var(--text-secondary);
  cursor: pointer;
  font-size: var(--font-size-xs);
}
.color-custom input {
  width: 26px;
  height: 22px;
  padding: 0;
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: transparent;
  cursor: pointer;
}
.image-toolbar {
  display: flex;
  align-items: center;
  gap: 3px;
  padding: 5px;
  border: 1px solid color-mix(in srgb, var(--border-color) 82%, white 8%);
  border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--bg-overlay) 95%, transparent);
  box-shadow: 0 14px 34px rgba(0, 0, 0, 0.4);
  backdrop-filter: blur(18px) saturate(145%);
  -webkit-backdrop-filter: blur(18px) saturate(145%);
  z-index: 411;
}
.image-control-group {
  display: flex;
  align-items: center;
  gap: 2px;
}
.image-toolbar button {
  min-width: 28px;
  height: 29px;
  display: grid;
  place-items: center;
  padding: 0 5px;
  border: 0;
  border-radius: var(--radius-xs);
  background: var(--bg-hover);
  color: var(--text-secondary);
  cursor: pointer;
  font-size: var(--font-size-xs);
}
.image-toolbar button:hover {
  background: var(--bg-raised);
  color: var(--text-primary);
}
.image-toolbar .icon-button--active {
  background: color-mix(in srgb, var(--accent-primary) 22%, transparent);
  color: var(--text-accent);
}
.image-width-readout {
  min-width: 52px;
  padding: 0 6px;
  color: var(--text-secondary);
  font-size: var(--font-size-xs);
  font-variant-numeric: tabular-nums;
  text-align: center;
  white-space: nowrap;
}
.image-toolbar .image-as-attachment {
  color: var(--text-accent);
}
.image-toolbar-separator {
  width: 1px;
  height: 21px;
  margin: 0 1px;
  background: var(--border-color);
}
.content {
  padding: 8px 12px;
  color: var(--text-primary);
  font-size: var(--font-size-md);
  line-height: var(--leading-editable);
}
.content :deep(.ProseMirror) {
  outline: none;
  min-height: 100%;
  font-family: inherit;
}
.content :deep(.ProseMirror > *:first-child) {
  margin-top: 0;
}
.content :deep(.ProseMirror h1),
.content :deep(.ProseMirror h2),
.content :deep(.ProseMirror h3) {
  margin: 0.85em 0 0.35em;
  color: var(--text-primary);
  line-height: 1.2;
  letter-spacing: -0.02em;
}
.content :deep(.ProseMirror h1) { font-size: 1.85em; }
.content :deep(.ProseMirror h2) { font-size: 1.45em; }
.content :deep(.ProseMirror h3) { font-size: 1.2em; }
.content :deep(.ProseMirror ul),
.content :deep(.ProseMirror ol) {
  padding-left: 1.45em;
  margin: 0.5em 0;
}
/* Tailwind's preflight strips list markers app-wide. */
.content :deep(.ProseMirror ul) { list-style-type: disc; }
.content :deep(.ProseMirror ul ul) { list-style-type: circle; }
.content :deep(.ProseMirror ul ul ul) { list-style-type: square; }
.content :deep(.ProseMirror ol) { list-style-type: decimal; }
.content :deep(.ProseMirror p.is-editor-empty:first-child::before) {
  color: var(--text-secondary);
  content: attr(data-placeholder);
  float: left;
  height: 0;
  pointer-events: none;
}
.content :deep(blockquote) {
  border-left: 3px solid var(--border-color);
  margin: 8px 0;
  padding-left: 12px;
  color: var(--text-secondary);
}
.content :deep(pre) {
  background: var(--bg-raised);
  padding: 12px;
  border-radius: var(--radius-sm);
  font-family: var(--font-mono);
  font-size: var(--font-size-sm);
  overflow-x: auto;
}
.content :deep(a) {
  color: var(--text-accent);
  text-decoration: underline;
}
.content :deep(img) {
  max-width: 100%;
  border-radius: var(--radius-sm);
}
.content :deep(.composer-image) {
  display: flex;
  justify-content: center;
  margin: 10px 0;
}
.content :deep(.composer-image[data-alignment='left']) { justify-content: flex-start; }
.content :deep(.composer-image[data-alignment='right']) { justify-content: flex-end; }
.content :deep(.composer-image-frame) {
  position: relative;
  max-width: 100%;
  border-radius: var(--radius-sm);
  outline: 1px solid transparent;
  transition: outline-color var(--duration-fast) ease;
}
.content :deep(.composer-image img) {
  display: block;
  height: auto;
}
.content :deep(.composer-image.ProseMirror-selectednode .composer-image-frame),
.content :deep(.composer-image.is-resizing .composer-image-frame),
.content :deep(.composer-image-frame:hover) {
  outline: 2px solid var(--accent-primary);
  outline-offset: 1px;
}
.content :deep(.composer-image-handle) {
  position: absolute;
  top: 50%;
  z-index: 2;
  width: 12px;
  height: 44px;
  transform: translateY(-50%);
  border: 2px solid var(--bg-surface);
  border-radius: var(--radius-full);
  background: var(--text-primary);
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.36);
  cursor: ew-resize;
  touch-action: none;
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--duration-fast) ease;
}
.content :deep(.composer-image-handle[data-image-handle='left']) { left: -6px; }
.content :deep(.composer-image-handle[data-image-handle='right']) { right: -6px; }
/* Only the edge that moves gets a handle: a left-aligned image grows to the right. */
.content :deep(.composer-image[data-alignment='left'] [data-image-handle='left']),
.content :deep(.composer-image[data-alignment='right'] [data-image-handle='right']) {
  display: none;
}
.content :deep(.composer-image.ProseMirror-selectednode .composer-image-handle),
.content :deep(.composer-image.is-resizing .composer-image-handle),
.content :deep(.composer-image-frame:hover .composer-image-handle) {
  opacity: 1;
  pointer-events: auto;
}
.content :deep(.composer-image-readout) {
  position: absolute;
  top: var(--space-xs);
  right: var(--space-xs);
  display: none;
  padding: 2px 6px;
  border-radius: var(--radius-xs);
  background: var(--bg-overlay);
  color: var(--text-primary);
  font-size: var(--font-size-xs);
  font-variant-numeric: tabular-nums;
  pointer-events: none;
}
.content :deep(.composer-image.is-resizing .composer-image-readout) {
  display: block;
}
.table-toolbar {
  padding: var(--space-xs);
  border: 1px solid var(--border-color);
  border-radius: var(--radius-sm);
  background: var(--bg-overlay);
  box-shadow: var(--shadow-lg);
  z-index: 411;
}
.table-toolbar-row {
  display: flex;
  align-items: center;
  gap: 2px;
}
.table-toolbar-separator {
  width: 1px;
  height: 18px;
  margin: 0 3px;
  background: var(--border-color);
}
/* Tables scroll inside their own frame; the composer never grows sideways. */
.content :deep(.tableWrapper) {
  max-width: 100%;
  margin: var(--space-sm) 0;
  overflow-x: auto;
}
.content :deep(table) {
  border-collapse: collapse;
}
.content :deep(td),
.content :deep(th) {
  position: relative;
  min-width: 5em;
}
.content :deep(td p),
.content :deep(th p) {
  margin: 0;
}
.content :deep(.selectedCell)::after {
  content: '';
  position: absolute;
  inset: 0;
  background: color-mix(in srgb, var(--accent-primary) 18%, transparent);
  pointer-events: none;
}
.link-panel {
  min-height: 0;
  padding: var(--space-lg);
  display: grid;
  align-content: start;
  gap: var(--space-sm);
  overflow: auto;
}
.link-panel h4 {
  margin: 0;
  color: var(--text-primary);
}
.link-panel label {
  display: grid;
  gap: 3px;
  font-size: var(--font-size-xs);
  color: var(--text-secondary);
}
.link-panel input {
  border: 1px solid var(--border-color);
  background: var(--bg-raised);
  border-radius: var(--radius-sm);
  padding: 8px 10px;
  color: var(--text-primary);
  font-family: inherit;
}
.link-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
</style>
