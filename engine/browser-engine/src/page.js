({offset, textOffset, index, action, search, limit}) => {
    const clean = (s, max = 160) => (s || "").slice(0, max).replace(/\s+/g, " ").trim()
    const name = el => clean(el.getAttribute("aria-label") ||
        el.labels?.[0]?.innerText || el.getAttribute("placeholder") ||
        el.getAttribute("alt") || el.title || el.innerText)
    const role = el => el.getAttribute("role") || (el.localName === "input" ? el.type : el.localName)
    const blocked = el => {
        const target = el.closest("label")?.control || el
        return target.matches("input[type=password i],input[type=file i],[autocomplete*=password i],[autocomplete=one-time-code i]") ||
            !!el.closest("[download]") || !!el.closest("a[href]:not([href^='#'])") &&
            !/^https?:$/.test(el.closest("a[href]").protocol)
    }
    const disabled = el => el.matches(":disabled") || !!el.closest("[inert],[aria-disabled=true]")
    const frameOffset = el => {
        let x = 0, y = 0
        for (let w = el.ownerDocument.defaultView; w !== window; w = w.parent) {
            const frame = w.frameElement
            if (!frame) return null
            const box = frame.getBoundingClientRect()
            x += box.left + frame.clientLeft
            y += box.top + frame.clientTop
        }
        return {x, y}
    }
    if (search !== undefined) return document.body?.innerText.includes(search) || false
    if (action) {
        const saved = globalThis.optimalRefs?.[index - 1]
        if (!saved || saved.url !== location.href) return {error: "stale_observation"}
        const {el} = saved
        const valid = () => el.isConnected && clean(role(el),40) === saved.role && name(el) === saved.name &&
            el.href === saved.href && el.ownerDocument === saved.document &&
            !blocked(el) && !disabled(el) && el.checkVisibility({visibilityProperty:true,opacityProperty:true})
        if (!valid()) return {error: "stale_observation"}
        if (action === "type" && (!el.matches("textarea,input") && !el.isContentEditable || el.readOnly ||
            el.localName === "input" && !["text","search","email","tel","url","number"].includes(el.type)))
            return {error: "blocked_target"}
        if (action === "type" || action === "press_key") {
            el.focus({preventScroll:true})
            if (el.getRootNode().activeElement !== el || !valid()) return {error:"stale_observation"}
        }
        const r = el.getBoundingClientRect()
        const frame = frameOffset(el)
        if (!frame || r.width <= 0 || r.height <= 0) return {error:"stale_observation"}
        const x = (Math.max(0,r.left + frame.x) + Math.min(innerWidth,r.right + frame.x)) / 2
        const y = (Math.max(0,r.top + frame.y) + Math.min(innerHeight,r.bottom + frame.y)) / 2
        if (x < 0 || x >= innerWidth || y < 0 || y >= innerHeight) return {error:"out_of_view"}
        let hit = document.elementFromPoint(x,y)
        let dx=x, dy=y
        for (let i=0; i<12 && hit; i++) {
            if (hit.shadowRoot) {
                const inner = hit.shadowRoot.elementFromPoint(dx,dy)
                if (!inner || inner === hit) break
                hit = inner
            } else if (hit.localName === "iframe" && hit.contentDocument) {
                const box=hit.getBoundingClientRect()
                dx-=box.left+hit.clientLeft
                dy-=box.top+hit.clientTop
                hit=hit.contentDocument.elementFromPoint(dx,dy)
            } else break
        }
        if (!hit || !el.contains(hit) || blocked(hit) || !valid()) return {error:"stale_observation"}
        return {x,y}
    }
    const refs = [], elements = [], headings = []
    const selector = "a[href],button,input:not([type=hidden]),select,textarea,summary,[role],[contenteditable=true],[tabindex]"
    let seen = 0, visited = 0, truncated = false
    function visit(root,depth) {
        if (depth > 12) return
        const tree = document.createTreeWalker(root,NodeFilter.SHOW_ELEMENT)
        for (let el; (el=tree.nextNode());) {
            if (truncated || ++visited > 30000) { truncated = true; return }
            if (el.shadowRoot) visit(el.shadowRoot,depth+1)
            if (el.localName === "iframe" && el.contentDocument) visit(el.contentDocument,depth+1)
            if (!el.matches(selector + ",h1,h2,h3,main,nav") || !el.getClientRects().length ||
                !el.checkVisibility({visibilityProperty:true,opacityProperty:true})) continue
            if (!el.matches(selector)) {
                if (headings.length < 24) headings.push([role(el),name(el)])
                continue
            }
            if (seen++ < offset) continue
            if (refs.length >= limit) { truncated = true; return }
            const record = {el,role:clean(role(el),40),name:name(el),url:location.href,href:el.href,document:el.ownerDocument}
            refs.push(record)
            const box = el.getBoundingClientRect(), frame = frameOffset(el)
            const item = {ref:refs.length,role:record.role,name:record.name}
            if (disabled(el)) item.disabled = true
            if (blocked(el)) item.blocked = true
            if (!frame || box.bottom + frame.y <= 0 || box.top + frame.y >= innerHeight) item.offscreen = true
            if (el.getRootNode().activeElement === el) item.focused = true
            if (el.matches("input[type=checkbox],input[type=radio]")) item.checked=el.checked
            if (!item.blocked && el.matches("input,textarea,select")) item.value=clean(el.value)
            if (el.localName === "a" && !item.blocked) item.href=clean(el.href,256)
            elements.push(item)
        }
    }
    visit(document,0)
    globalThis.optimalRefs = refs
    const body = document.body?.innerText || ""
    let end = textOffset + 6000
    if (body.charCodeAt(end - 1) >= 0xd800 && body.charCodeAt(end - 1) <= 0xdbff) end--
    return {url:location.href.slice(0,4096),title:clean(document.title), viewport:[innerWidth,innerHeight],
        scroll:[scrollX,scrollY], ready:document.readyState, headings, elements,
        text:body.slice(textOffset,end),text_truncated:body.length>end, elements_truncated:truncated,
        next_text_offset:body.length>end && end<=1000000 ? end : undefined,
        next_offset:truncated && refs.length===limit && offset+limit<=10000 ? offset+limit : undefined}
}
