/// Minimal surface stylesheet for `agyx` on top of Tern's native OMP chat skins.
///
/// The surface opens with `role: "omp.session"` and uses Tern's public `chatPart` / `composerPart`
/// protocol so Tern's built-in Reader, Spine, and Console skins handle transcript layout, user
/// bubbles, thought rails, work folds, floating glass composer, and caret-anchored pickers.
pub const AGY_SURFACE_CSS: &str = r#"
[data-chat-part='reply'] > .sf-md .md {
  font-family: var(--sans), 'PingFang SC', 'Hiragino Sans GB', sans-serif;
  font-size: 13.5px;
  line-height: 1.65;
}
[data-chat-part='reply'] > .sf-md .md :is(h1, h2, h3, h4)::before {
  content: none !important;
  display: none !important;
}
[data-chat-part='reply'] > .sf-md .md :is(h1, h2, h3, h4) {
  font-family: var(--sans), 'PingFang SC', 'Hiragino Sans GB', sans-serif !important;
  font-weight: 700 !important;
  line-height: 1.35 !important;
  color: var(--t1) !important;
  margin: 6px 0 0 !important;
}
[data-chat-part='reply'] > .sf-md > .md:first-child > :is(h1, h2, h3, h4):first-child {
  margin-top: 0 !important;
}
[data-chat-part='reply'] > .sf-md .md h1 { font-size: 18px !important; }
[data-chat-part='reply'] > .sf-md .md h2 { font-size: 16px !important; }
[data-chat-part='reply'] > .sf-md .md h3 { font-size: 15px !important; }
[data-chat-part='reply'] > .sf-md .md h4 { font-size: 14px !important; }
[data-chat-part='reply'] > .sf-md .md :is(p, li, .li-t, h1, h2, h3, h4, td, th, blockquote) > code {
  font-family: var(--mono) !important;
  font-size: 12px !important;
  line-height: 1.35 !important;
  padding: 1px 5px !important;
  border-radius: 5px !important;
  color: var(--t1) !important;
}
[data-chat-part='reply'] > .sf-md .md :is(ul, ol) { margin: 4px 0 8px; }
[data-chat-part='reply'] > .sf-md .md li { margin: 3px 0; line-height: 1.65; }
[data-chat-part='reply'] > .sf-md .md li::marker { color: var(--t3); }
[data-chat-part='reply'] > .sf-md .md blockquote { margin: 6px 0; color: var(--t2); }
.sf-overlay .sf-scroll.scroll,
.sf-tool .sf-scroll.scroll {
  flex: 0 1 auto !important;
}
.sf-overlay .sf-scroll.scroll > .sf-scroll-view,
.sf-tool .sf-scroll.scroll > .sf-scroll-view {
  flex: 0 1 auto !important;
}
.sf-tool .sf-tool-title {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
}
.sf-tool[data-tk='text'] .sf-tool-title {
  flex: 0 1 auto;
}
.sf-tool:is([data-tk='command'], [data-tk='path'], [data-tk='pattern'], [data-tk='query']) .sf-tool-title {
  max-width: min(240px, 40%);
}
.sf-tool .sf-tool-approved {
  display: inline-flex !important;
  align-items: center !important;
  align-self: center !important;
  vertical-align: middle !important;
  gap: 4px !important;
  border-radius: 999px !important;
  padding: 2px 9px 1px 8px !important;
  line-height: 1.2 !important;
  transform: translateY(-1px);
}
.sf-tool .sf-tool-approved > .ico {
  flex: none;
  align-self: center;
  transform: translateY(-0.5px);
}
[data-role='agy.brand.avatar'] .av-face {
  background: light-dark(#ffffff, #1e2638) !important;
  box-shadow: inset 0 0 0 1px light-dark(rgb(0 0 0 / 10%), rgb(255 255 255 / 14%)) !important;
  padding: 4px !important;
  box-sizing: border-box !important;
}
[data-role='agy.brand.avatar'] img.sf-thumb {
  width: 100%;
  height: 100%;
  object-fit: contain;
}
[data-chat-part='welcome'] > .sf-card-body {
  align-items: center !important;
}
[data-chat-part='welcome'] > .sf-card-body > .sf-col {
  width: 100%;
  margin-left: auto;
  margin-right: auto;
  align-items: center !important;
}
[data-chat-part='welcome']:is(.sf-chat-spine *) {
  padding-right: 40px !important;
  box-sizing: border-box !important;
}
[data-chat-part='welcome'] .sf-text {
  text-align: center;
  text-wrap: balance;
}
[data-role='omp.editor'] > .sf-meter[data-role='omp.composer.context'] + .sf-editor {
  margin-top: 6px;
}
[data-composer-part='bar'] > [data-role='agy.composer.end'] {
  order: 99;
  margin-left: auto;
}
.sf-button[data-role='agy.composer.send'] {
  min-width: 30px;
  padding: 0 8px;
  border-radius: 7px;
}
[data-composer-part='composer'] .sf-editor .sf-t-pending {
  color: var(--ansi5, var(--live));
}
.sf-text[data-role='agy.dock.keys'] {
  text-align: center;
}
.sf-row[data-role='agy.composer.chips'] {
  padding: 4px 0;
  gap: 8px;
}
.sf-row[data-role='agy.image-chip'] {
  position: relative;
  padding: 6px 14px 6px 6px;
  border-radius: 14px;
  background: var(--raise);
  border: 1px solid var(--l2);
  align-items: center;
  gap: 0;
}
.sf-row[data-role='agy.image-chip.body'] {
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.sf-col[data-role='agy.image-chip.thumb'] {
  width: 48px;
  height: 48px;
  flex: none;
  border-radius: 10px;
  overflow: hidden;
  background: light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.07));
  align-items: center;
  justify-content: center;
}
.sf-col[data-role='agy.image-chip.thumb'] > .sf-image {
  width: 48px;
  height: 48px;
  max-width: 48px;
  max-height: 48px;
  object-fit: contain;
  border-radius: 8px;
  box-shadow: none;
}
.sf-col[data-role='agy.image-chip.meta'] {
  gap: 3px;
  padding-right: 4px;
  justify-content: center;
}
.sf-text[data-role='agy.image-chip.title'] {
  font-size: 13.5px;
  line-height: 1.25;
}
.sf-text[data-role='agy.image-chip.title'] .sf-t-accent {
  color: var(--accent);
}
.sf-text[data-role='agy.image-chip.dims'] {
  font-size: 13px;
  line-height: 1.2;
}
.sf-button[data-role='agy.image-chip.remove'] {
  position: absolute;
  top: -7px;
  right: -7px;
  width: 20px;
  height: 20px;
  min-width: 20px;
  min-height: 20px;
  padding: 0;
  border-radius: 999px;
  background: var(--card);
  border: 1px solid var(--l3);
  color: var(--t2);
  opacity: 0;
  transition: opacity 0.12s ease;
}
.sf-row[data-role='agy.image-chip']:hover > .sf-button[data-role='agy.image-chip.remove'] {
  opacity: 1;
}
.sf-prefs:is(.sf-chat-spine *) .pf-seg > .mthumb {
  display: none !important;
}
.sf-prefs:is(.sf-chat-spine *) .pf-seg > button {
  border-radius: 0 !important;
}
.sf-col[data-role='agy.followup.form'] {
  width: 100%;
  min-width: 0;
  padding-right: 10px;
  box-sizing: border-box;
}
.sf-col[data-role='agy.followup.form'] > .sf-field {
  width: 100%;
  min-width: 0;
}
.sf-col[data-role='agy.followup.options'] {
  width: 100%;
  min-width: 0;
  align-items: stretch;
}
.sf-button[data-role='agy.followup.option'] {
  width: 100%;
  max-width: 100%;
  min-width: 0;
  height: auto !important;
  min-height: 28px;
  padding: 6px 10px !important;
  justify-content: flex-start !important;
  align-items: flex-start !important;
  text-align: left !important;
  white-space: normal !important;
  overflow-wrap: anywhere !important;
  word-break: break-word !important;
  line-height: 1.45 !important;
  box-sizing: border-box;
}
.sf-button[data-role='agy.followup.option'] > span {
  min-width: 0;
  white-space: normal !important;
  overflow: visible !important;
  text-overflow: clip !important;
  overflow-wrap: anywhere !important;
  word-break: break-word !important;
  text-align: left !important;
}
"#;
