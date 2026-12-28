// Progressive enhancement for the connector catalog directory:
// category single-select, protocol filter, and text search intersect cleanly
// without duplicating multi-category entries or changing default order.
(() => {
  const directory = document.querySelector(".connector-directory");
  if (!directory) return;

  const zh = document.documentElement.lang === "zh-CN";
  const searchWrap = directory.querySelector("[data-connector-search]");
  const searchInput = directory.querySelector("#connector-query");
  const protocolWrap = directory.querySelector("[data-branch-wrap]");
  const protocolSelect = directory.querySelector("[data-branch-filter]");
  const eventsButton = directory.querySelector("[data-connector-events-only]");
  const categoryButtons = [...directory.querySelectorAll("[data-connector-category]")];
  const sections = [...directory.querySelectorAll("[data-connector-section]")];
  const results = directory.querySelector("[data-connector-results]");
  const empty = directory.querySelector("[data-connector-empty]");
  const clearButton = directory.querySelector("[data-connector-clear]");
  const entries = [...directory.querySelectorAll(".connector-entry")].map((element) => ({
    element,
    protocol: element.dataset.branch || "",
    supportsEvents: element.dataset.connectorEvents === "true",
    categories: (element.dataset.connectorCategories || "")
      .split(/\s+/)
      .filter(Boolean),
    searchText: (element.dataset.connectorSearch || element.textContent || "")
      .normalize("NFKC")
      .toLocaleLowerCase(),
  }));

  let selectedCategory = "";
  let selectedProtocol = "all";
  let eventsOnly = false;

  function applyFilters() {
    const query = (searchInput?.value || "")
      .normalize("NFKC")
      .toLocaleLowerCase()
      .trim();
    const terms = query ? query.split(/\s+/).filter(Boolean) : [];
    let visible = 0;

    for (const entry of entries) {
      const categoryOk =
        selectedCategory === "" || entry.categories.includes(selectedCategory);
      const protocolOk =
        selectedProtocol === "all" || entry.protocol === selectedProtocol;
      const eventsOk = !eventsOnly || entry.supportsEvents;
      const textOk = terms.every((term) => entry.searchText.includes(term));
      const matched = categoryOk && protocolOk && eventsOk && textOk;
      entry.element.hidden = !matched;
      if (matched) visible += 1;
    }

    for (const section of sections) {
      const sectionVisible = section.querySelectorAll(".connector-entry:not([hidden])").length;
      section.hidden = sectionVisible === 0;
      const countBadge = section.querySelector(".connector-section-count");
      if (countBadge) countBadge.textContent = String(sectionVisible);
    }

    for (const button of categoryButtons) {
      const isActive = (button.dataset.connectorCategory ?? "") === selectedCategory;
      button.setAttribute("aria-pressed", isActive ? "true" : "false");
    }
    if (eventsButton) {
      eventsButton.setAttribute("aria-pressed", eventsOnly ? "true" : "false");
    }

    if (results) {
      results.hidden = false;
      results.textContent = zh
        ? `显示 ${visible} / ${entries.length} 个连接器`
        : `Showing ${visible} of ${entries.length} connectors`;
    }
    if (empty) {
      empty.hidden = visible !== 0;
    }
  }

  function clearFilters() {
    selectedCategory = "";
    selectedProtocol = "all";
    eventsOnly = false;
    if (searchInput) searchInput.value = "";
    if (protocolSelect) protocolSelect.value = "all";
    applyFilters();
  }

  if (searchWrap) searchWrap.hidden = false;
  if (protocolWrap) protocolWrap.hidden = false;

  searchInput?.addEventListener("input", applyFilters);
  protocolSelect?.addEventListener("change", () => {
    selectedProtocol = protocolSelect.value || "all";
    applyFilters();
  });
  eventsButton?.addEventListener("click", () => {
    eventsOnly = !eventsOnly;
    applyFilters();
  });
  for (const button of categoryButtons) {
    button.addEventListener("click", () => {
      selectedCategory = button.dataset.connectorCategory ?? "";
      applyFilters();
    });
  }
  clearButton?.addEventListener("click", clearFilters);

  applyFilters();
})();
