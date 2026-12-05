({ref, action, value}) => {
  const elements = [...document.querySelectorAll('[data-koba-ref]')].filter(e => e.getAttribute('data-koba-ref') === ref);
  if (elements.length !== 1) return {state:'stale'};
  const el = elements[0];
  const disabled = el.matches(':disabled') || el.getAttribute('aria-disabled') === 'true';
  if (action === 'upload') return {state:el.matches('input[type=file]') && !disabled ? 'ready' : 'invalid'};
  if (disabled) return {state:'disabled'};
  if (action === 'select') {
    if (!el.matches('select')) return {state:'invalid'};
    const option = [...el.options].find(o => o.value === value && !o.disabled && !o.closest('optgroup[disabled]'));
    if (!option) return {state:'missing_option'};
    if (!el.multiple) el.value = value;
    else for (const o of el.options) o.selected = o === option;
    el.dispatchEvent(new Event('input',{bubbles:true,composed:true}));
    el.dispatchEvent(new Event('change',{bubbles:true}));
    return {state:'ready',selected:[...el.selectedOptions].map(o=>o.value)};
  }
  if (action === 'fill' || action === 'focus') {
    const style = getComputedStyle(el);
    if (!el.getClientRects().length || style.visibility !== 'visible') return {state:'hidden'};
    if (action === 'fill') {
      const editable = el.isContentEditable || el.matches('textarea,input:not([type]),input[type=text],input[type=password],input[type=search],input[type=email],input[type=tel],input[type=url],input[type=number]');
      if (!editable || el.readOnly) return {state:'invalid'};
    }
    el.focus();
    if (document.activeElement !== el && !el.contains(document.activeElement)) return {state:'invalid'};
    if (action === 'fill') {
      if (el.isContentEditable) {
        const range = document.createRange();
        range.selectNodeContents(el);
        const selection = getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
      } else {
        el.select();
      }
    }
    return {state:'ready'};
  }
  el.scrollIntoView({block:'center',inline:'center',behavior:'instant'});
  const rect = el.getBoundingClientRect();
  const style = getComputedStyle(el);
  const left = Math.max(0,rect.left), top = Math.max(0,rect.top);
  const right = Math.min(innerWidth,rect.right), bottom = Math.min(innerHeight,rect.bottom);
  if (right <= left || bottom <= top || style.visibility !== 'visible') return {state:'hidden'};
  const x = (left+right)/2, y = (top+bottom)/2;
  const hit = document.elementFromPoint(x,y);
  if (hit !== el && !el.contains(hit)) return {state:'overlay'};
  return {state:'ready',x,y};
}
