const shapes = {
  terminal: '<path d="m5 7 5 5-5 5m8 0h6"/>',
  sidebar: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>',
  folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/>',
  menu: '<path d="M4 6h16M4 12h16M4 18h16"/>',
  drive: '<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 14h18m-4 2.5h1"/>',
  chevron: '<path d="m9 6 6 6-6 6"/>',
  arrow: '<path d="M4 12h15m-6-6 6 6-6 6"/>',
  right: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M12 4v16"/>',
  bottom: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 12h18"/>',
  removePane: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M8 12h8"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
};

export function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.65');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.innerHTML = shapes[name];
  return svg;
}
