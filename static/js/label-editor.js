/* Legacy Labels page retired. Label editing lives on Templates > Label. */
(function () {
  'use strict';
  function load() {
    if (window.TemplatesPage) return TemplatesPage.openLabelTab();
  }
  window.LabelEditor = { load };
})();
