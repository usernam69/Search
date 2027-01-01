// Reader view: the article alone, in a narrow column. Run again to reload the page.
(() => {
  if (window.__searchReader) return location.reload();
  // The smallest block that still holds most of the page's paragraphs.
  const text = el => [...el.querySelectorAll('p')].reduce((n, p) => n + p.textContent.length, 0);
  const all = text(document.body);
  if (all < 500) return;
  const best = [...document.querySelectorAll('article, main, section, div')]
    .filter(el => text(el) >= all * 0.7)
    .sort((a, b) => a.textContent.length - b.textContent.length)[0] || document.body;
  window.__searchReader = true;
  const story = best.cloneNode(true);
  story.querySelectorAll('script, style, iframe, nav, aside, form, button, input, [aria-hidden="true"]').forEach(e => e.remove());
  story.querySelectorAll('[style], [class]').forEach(e => { e.removeAttribute('style'); e.removeAttribute('class'); });
  story.removeAttribute('class');
  story.removeAttribute('style');
  const heading = document.createElement('h1');
  heading.textContent = (document.querySelector('h1') || {}).textContent || document.title;
  if (story.querySelector('h1')) heading.remove();
  const page = document.createElement('main');
  page.append(...(story.querySelector('h1') ? [story] : [heading, story]));
  document.querySelectorAll('style, link[rel="stylesheet"]').forEach(e => e.remove());
  document.body.removeAttribute('class');
  document.body.removeAttribute('style');
  document.body.replaceChildren(page);
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(`:root { color-scheme: light dark; }
    body { margin: 0; background: Canvas; color: CanvasText; font: 19px/1.65 Georgia, serif; }
    main { max-width: 34em; margin: 0 auto; padding: 48px 24px 96px; }
    h1 { font-size: 1.7em; line-height: 1.2; }
    img, video, table, pre { max-width: 100%; height: auto; }
    pre { overflow: auto; }`);
  document.adoptedStyleSheets = [sheet];
  scrollTo(0, 0);
})();
