/** 単一選択の小さな select とモデル詳細の select は、DOM 内の一覧を使う。 */
export function installNumericSelects(): void {
  let closeCurrent: (() => void) | undefined;
  const visibleOptions = (select: HTMLSelectElement) => Array.from(select.options).filter((option) =>
    !option.hidden && !option.closest('optgroup[hidden]') && getComputedStyle(option).display !== 'none' && getComputedStyle(option).visibility !== 'hidden' &&
    (!(option.parentElement instanceof HTMLOptGroupElement) || (getComputedStyle(option.parentElement).display !== 'none' && getComputedStyle(option.parentElement).visibility !== 'hidden')));
  const eligible = (select: HTMLSelectElement) => {
    const options = visibleOptions(select);
    return !select.matches(':disabled, [readonly], [aria-readonly="true"]') && select.getClientRects().length > 0 && getComputedStyle(select).visibility !== 'hidden' && !select.multiple && select.size <= 1 && options.length > 0 && (options.length <= 10 || !!select.closest('#crawlModelSettingsDialog[open]'));
  };
  const open = (select: HTMLSelectElement) => {
    closeCurrent?.();
    const options = visibleOptions(select);
    // Native modal dialogs are in the top layer; a body-level popup is inert behind them.
    const dialog = select.closest<HTMLDialogElement>('dialog[open]');
    const popup = document.createElement('div');
    popup.className = 'numeric-select-popup';
    popup.id = 'numeric-select-popup';
    const previousExpanded = select.getAttribute('aria-expanded');
    const previousControls = select.getAttribute('aria-controls');
    select.setAttribute('aria-expanded', 'true');
    select.setAttribute('aria-controls', popup.id);
    let search = '';
    let searchTime = 0;
    popup.tabIndex = -1;
    popup.setAttribute('role', 'listbox');
    popup.setAttribute('aria-label', select.getAttribute('aria-label') || select.labels?.[0]?.textContent?.trim() || select.title || '選択');
    let index = Math.max(0, options.indexOf(select.selectedOptions[0]));
    const disabled = (option: HTMLOptionElement) => option.disabled || !!option.closest('optgroup:disabled');
    const scrollActive = () => {
      const item = popup.children[index] as HTMLElement | undefined;
      if (!item || !popup.isConnected) return;
      const top = item.offsetTop, bottom = top + item.offsetHeight;
      if (top < popup.scrollTop) popup.scrollTop = top;
      else if (bottom > popup.scrollTop + popup.clientHeight) popup.scrollTop = bottom - popup.clientHeight;
    };
    const paint = () => {
      popup.setAttribute('aria-activedescendant', `numeric-select-option-${index}`);
      Array.from(popup.children).forEach((node, i) => {
        node.classList.toggle('active', i === index);
        node.setAttribute('aria-selected', String(options[i].selected));
      });
      if (popup.isConnected) scrollActive();
    };
    const close = (focus: boolean) => {
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('resize', closeWithoutFocus);
      dialog?.removeEventListener('close', closeWithoutFocus);
      popup.remove();
      for (const [name, value] of [['aria-expanded', previousExpanded], ['aria-controls', previousControls]] as const) {
        if (value === null) select.removeAttribute(name);
        else select.setAttribute(name, value);
      }
      if (closeCurrent === closeWithoutFocus) closeCurrent = undefined;
      if (focus && select.isConnected) select.focus();
    };
    const closeWithoutFocus = () => close(false);
    const onScroll = (event: Event) => {
      if (!popup.contains(event.target as Node)) close(false);
    };
    const outside = (event: PointerEvent) => {
      if (!popup.contains(event.target as Node)) close(false);
    };
    const choose = (i: number) => {
      const option = options[i];
      if (!option || disabled(option) || !eligible(select) || !option.isConnected || !visibleOptions(select).includes(option)) return;
      const oldValue = select.value;
      select.selectedIndex = Array.from(select.options).indexOf(option);
      const changed = select.value !== oldValue;
      close(true);
      if (changed) {
        select.dispatchEvent(new Event('input', { bubbles: true }));
        select.dispatchEvent(new Event('change', { bubbles: true }));
      }
    };
    options.forEach((option, i) => {
      const item = document.createElement('div');
      item.id = `numeric-select-option-${i}`;
      item.setAttribute('role', 'option');
      item.setAttribute('aria-disabled', String(disabled(option)));
      item.textContent = option.textContent;
      item.addEventListener('click', () => choose(i));
      popup.appendChild(item);
    });
    paint();
    (dialog ?? document.body).appendChild(popup);
    const rect = select.getBoundingClientRect();
    popup.style.minWidth = `${Math.min(rect.width, innerWidth - 8)}px`;
    popup.style.maxWidth = `${Math.max(1, innerWidth - 8)}px`;
    popup.style.left = `${Math.max(4, Math.min(rect.left, innerWidth - popup.offsetWidth - 4))}px`;
    const below = Math.max(0, innerHeight - rect.bottom - 4);
    const above = Math.max(0, rect.top - 4);
    const openBelow = popup.offsetHeight <= below || below >= above;
    popup.style.maxHeight = `${Math.max(1, Math.min(innerHeight * 0.5, openBelow ? below : above))}px`;
    popup.style.top = `${openBelow ? rect.bottom : Math.max(4, rect.top - popup.offsetHeight)}px`;
    scrollActive();
    popup.addEventListener('keydown', (event) => {
      if (event.isComposing || event.repeat || event.ctrlKey || event.altKey || event.metaKey) return;
      // 数字は label の typeahead よりも即決定を優先する。
      if (options.length <= 10 && /^[0-9]$/.test(event.key)) {
        event.preventDefault(); event.stopPropagation();
        choose(event.key === '0' ? 9 : Number(event.key) - 1);
      } else if (event.key === 'Escape') {
        event.preventDefault(); event.stopPropagation(); close(true);
      } else if (event.key === 'Tab') {
        close(true);
      } else if (event.key === 'Enter' || event.key === ' ') {
        event.preventDefault(); event.stopPropagation(); choose(index);
      } else if (event.key === 'Home' || event.key === 'End') {
        event.preventDefault(); event.stopPropagation();
        const indices = options.map((_, i) => i);
        if (event.key === 'End') indices.reverse();
        const found = indices.find((i) => !disabled(options[i]));
        if (found !== undefined) { index = found; paint(); }
      } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault(); event.stopPropagation();
        const step = event.key === 'ArrowDown' ? 1 : -1;
        for (let i = index + step; i >= 0 && i < options.length; i += step) {
          if (!disabled(options[i])) { index = i; paint(); break; }
        }
      } else if (event.key.length === 1) {
        event.preventDefault(); event.stopPropagation();
        const now = Date.now();
        search = (now - searchTime < 1000 ? search : '') + event.key.toLocaleLowerCase();
        searchTime = now;
        const found = options.findIndex((option) => !disabled(option) && option.label.trim().toLocaleLowerCase().startsWith(search));
        if (found >= 0) { index = found; paint(); }
      }
    });
    closeCurrent = closeWithoutFocus;
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', closeWithoutFocus);
    dialog?.addEventListener('close', closeWithoutFocus, { once: true });
    popup.focus({ preventScroll: true });
  };
  document.addEventListener('pointerdown', (event) => {
    const select = event.target;
    if (event.button !== 0 || !(select instanceof HTMLSelectElement) || !eligible(select)) return;
    event.preventDefault();
    open(select);
  }, true);
  document.addEventListener('keydown', (event) => {
    const select = event.target;
    if (!(select instanceof HTMLSelectElement) || !eligible(select) || event.isComposing || event.repeat || event.ctrlKey || event.metaKey) return;
    if ((event.key === ' ' || event.key === 'Enter') && !event.altKey || event.key === 'ArrowDown' && event.altKey) {
      event.preventDefault();
      open(select);
    }
  }, true);
}
