({textLimit, elementLimit}) => {
  const body = document.body;
  if (!body) throw new Error("body not ready");
  const source = body.innerText;
  let text = "", textTruncated = false, size = 0;
  for (const character of source) {
    if (size >= textLimit) { textTruncated = true; break; }
    text += character;
    size++;
  }
  document.querySelectorAll('[data-koba-ref]').forEach(el => el.removeAttribute('data-koba-ref'));
  const selector = [
    'a[href]', 'button', 'input', 'textarea', 'select', 'summary',
    '[role="button"]', '[role="link"]', '[role="checkbox"]', '[role="radio"]',
    '[role="tab"]', '[contenteditable="true"]'
  ].join(',');
  const nodes = [];
  for (const el of document.querySelectorAll(selector)) {
    if (nodes.length >= elementLimit) break;
    const style = window.getComputedStyle(el);
    if (!el.matches('input[type="file"]') &&
        (style.visibility === 'hidden' || style.display === 'none' || !el.getClientRects().length)) continue;
    nodes.push(el);
  }
  const elements = nodes.map((el, index) => {
    const ref = 'e' + (index + 1);
    el.setAttribute('data-koba-ref', ref);
    const label = (el.innerText || el.textContent || '').trim();
    const type = (el.getAttribute('type') || '').toLowerCase();
    const value = type === 'password' ? '<redacted>' : ('value' in el ? String(el.value || '') : '');
    return {
      ref, tag: el.tagName.toLowerCase(), role: el.getAttribute('role') || '',
      type: el.getAttribute('type') || '',
      name: el.getAttribute('aria-label') || el.getAttribute('title') ||
        el.getAttribute('placeholder') || label.slice(0, 240),
      href: el.getAttribute('href') || '', value: value.slice(0, 240),
      disabled: Boolean(el.disabled),
    };
  });
  return {text, text_truncated: textTruncated, elements, element_count: elements.length};
}
