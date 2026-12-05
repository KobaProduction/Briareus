() => {
  if (!document.hasFocus()) return '';
  let active = document.activeElement;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
    if (active.type === 'password') return '';
    const start = active.selectionStart, end = active.selectionEnd;
    return start !== null && end !== null ? active.value.slice(start, end) : '';
  }
  const selection = active?.getRootNode?.().getSelection?.() ?? window.getSelection();
  return selection?.toString() ?? '';
}
