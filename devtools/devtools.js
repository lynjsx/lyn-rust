/*
 * Lyn DevTools: runs once per DevTools window. Adds the Lyn panel (panel.html) and, in the Elements panel, a
 * Lyn pane with the component the selected element belongs to.
 */
chrome.devtools.panels.create('Lyn', 'icons/16.png', 'panel.html', (panel) => {
  let win = null;
  // The panel asks the page for its components only while it is shown
  panel.onShown.addListener((w) => {
    win = w;
    if (w.lynPanel) w.lynPanel.shown(true);
  });
  panel.onHidden.addListener(() => {
    if (win && win.lynPanel) win.lynPanel.shown(false);
  });
});

// The island or component around $0 (the element selected in the Elements panel), with its live state: it runs
// in the page, on its own (the panel may never have been opened)
const AROUND_SELECTED = `(function (el) {
  for (; el && el.nodeType === 1; el = el.parentElement) {
    var inst = el.__lynC;
    if (inst && inst.owner && inst.owner.el === el && inst.ctx) {
      return { component: String(inst.ctx.component), state: inst.ctx.state, props: inst.ctx.props, element: el };
    }
    if (el.hasAttribute('data-pe-id') && el.hasAttribute('data-pe-comp')) {
      return { component: el.getAttribute('data-pe-comp'), state: el.__peState, element: el };
    }
  }
  return { component: null };
})($0)`;

if (chrome.devtools.panels.elements && chrome.devtools.panels.elements.createSidebarPane) {
  chrome.devtools.panels.elements.createSidebarPane('Lyn', (pane) => {
    const show = () => pane.setExpression(AROUND_SELECTED, 'Lyn component');
    show();
    chrome.devtools.panels.elements.onSelectionChanged.addListener(show);
  });
}
