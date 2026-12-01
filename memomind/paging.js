// Split a result into glasses pages so nothing is clipped off the 600x350 card.
// ponytail: wraps by character count, not measured glyph width; lower LINE_CHARS if a line still wraps on the glasses.
export const LINE_CHARS = 46;
export const PAGE_LINES = 7; // plus a blank line and the footer = 9 lines, what the card holds

export function paginate(text, lineChars = LINE_CHARS, pageLines = PAGE_LINES) {
  const lines = [];
  for (const paragraph of String(text ?? '').split('\n')) {
    let line = '';
    for (let word of paragraph.split(/\s+/).filter(Boolean)) {
      while (word.length > lineChars) { // a URL or code longer than a line: hard-break it
        if (line) { lines.push(line); line = ''; }
        lines.push(word.slice(0, lineChars));
        word = word.slice(lineChars);
      }
      if (line && line.length + 1 + word.length > lineChars) { lines.push(line); line = word; } else line = line ? `${line} ${word}` : word;
    }
    lines.push(line); // keeps blank lines between paragraphs
  }
  const pages = [];
  let page = [];
  for (const line of lines) {
    if (!page.length && !line) continue; // never start a page with a blank line
    page.push(line);
    if (page.length === pageLines) { pages.push(page.join('\n').trimEnd()); page = []; }
  }
  if (page.some(Boolean)) pages.push(page.join('\n').trimEnd());
  return pages.length ? pages : [''];
}

// One page plus a footer naming what each gesture does here, e.g. "2/3 · press next · double back · hold close".
// Kept within LINE_CHARS even at 10+ pages so the footer never wraps.
export function pageText(pages, index) {
  const parts = [];
  if (pages.length > 1) parts.push(`${index + 1}/${pages.length}`);
  parts.push(index + 1 < pages.length ? 'press next' : 'press done');
  if (index > 0) parts.push('double back');
  parts.push('hold close');
  return `${pages[index]}\n\n${parts.join(' · ')}`;
}
