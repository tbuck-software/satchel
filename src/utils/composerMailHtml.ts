/**
 * The composer writes lines, the way Gmail and Apple Mail do: a paragraph has
 * no margin and an empty one is a blank line. Recipients' clients give a bare
 * `<p>` 1em above and below, and an empty one no height, so both are written
 * into the HTML.
 */
export function composerMailHtml(html: string): string {
  if (!html.includes('<p')) return html;
  const template = document.createElement('template');
  template.innerHTML = html;
  for (const paragraph of template.content.querySelectorAll('p')) {
    const style = paragraph.getAttribute('style');
    if (!/(?:^|;)\s*margin\s*:/i.test(style ?? '')) {
      paragraph.setAttribute('style', style ? `margin:0;${style}` : 'margin:0');
    }
    if (!paragraph.hasChildNodes()) paragraph.append(document.createElement('br'));
  }
  return template.innerHTML;
}
