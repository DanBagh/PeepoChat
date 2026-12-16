//! A panic in the browser build can't unwind: the app is left half-way
//! through an update, so every later event fails and the canvas freezes.
//! Instead of a frozen page, say so and offer a reload.

pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        show(&info.to_string());
    }));
}

fn show(details: &str) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    if document.get_element_by_id("crash").is_some() {
        return;
    }
    let Ok(overlay) = document.create_element("div") else { return };
    overlay.set_id("crash");
    let _ = overlay.set_attribute(
        "style",
        "position:fixed;inset:0;z-index:10;display:flex;align-items:center;justify-content:center;\
         background:rgba(15,16,19,.92);color:#efeff1;font:14px/1.5 system-ui,sans-serif",
    );
    overlay.set_inner_html(
        "<div style=\"max-width:520px;padding:24px;text-align:center\">\
         <h2 style=\"margin:0 0 8px;font-size:20px\">Something went wrong</h2>\
         <p style=\"margin:0 0 16px;color:#adadb8\">PeepoChat stopped working. Reload the page to start it again; your channels and sign-ins are kept.</p>\
         <button onclick=\"location.reload()\" style=\"font:inherit;padding:8px 18px;border:0;border-radius:8px;background:#00c35a;color:#0f1013;cursor:pointer\">Reload</button>\
         <details style=\"margin-top:16px;text-align:left;color:#7d7d86\"><summary style=\"cursor:pointer\">Details</summary>\
         <pre id=\"crash-details\" style=\"white-space:pre-wrap;font-size:12px\"></pre></details></div>",
    );
    if let Some(body) = document.body() {
        let _ = body.append_child(&overlay);
    }
    if let Some(pre) = document.get_element_by_id("crash-details") {
        pre.set_text_content(Some(details));
    }
}
