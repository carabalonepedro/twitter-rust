/** @typedef {'chrome' | 'edge' | 'firefox' | 'ios' | 'mac'} Browser */
/** @typedef {Browser | 'legacy' | 'firefox-proton'} OptionsStyle */

/** @returns {Browser} */
export function detectBrowser(userAgent = navigator.userAgent) {
  const ua = userAgent.toLowerCase()
  if (ua.includes('firefox')) return 'firefox'
  if (ua.includes('edg/')) return 'edge'
  if (ua.includes('safari') && !ua.includes('chrome'))
    return ua.includes('iphone') || ua.includes('ipad') ? 'ios' : 'mac'
  return 'chrome'
}

/**
 * @param {string} selected
 * @param {Browser} browser
 * @returns {OptionsStyle}
 */
export function resolveOptionsStyle(selected, browser) {
  return ['chrome', 'edge', 'firefox', 'ios', 'mac', 'legacy', 'firefox-proton'].includes(selected)
    ? /** @type {OptionsStyle} */ (selected)
    : browser
}
