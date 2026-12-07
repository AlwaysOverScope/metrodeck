use crate::store::{InvoiceRecord, InvoiceStatus};

/// Sanitize plain text for single-line / notification rendering by replacing CR/LF with spaces
/// and stripping all remaining control characters (prevents log/header/push-card spoofing).
pub fn sanitize_plain_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Render a clean human-readable plain-text preview (ideal for Android phone push cards).
pub fn render_preview_text(inv: &InvoiceRecord) -> String {
    let mut lines = Vec::new();
    let header_status = match inv.status {
        InvoiceStatus::Draft => "DRAFT INVOICE",
        InvoiceStatus::Sending => "SENDING INVOICE",
        InvoiceStatus::Sent => "SENT INVOICE",
    };
    let currency = sanitize_plain_text(&inv.currency);
    lines.push(format!("{header_status} {}", sanitize_plain_text(&inv.draft_id)));
    lines.push(format!("Client: {}", sanitize_plain_text(&inv.client)));
    if !inv.recipient_email.is_empty() {
        lines.push(format!("To: {}", sanitize_plain_text(&inv.recipient_email)));
    }
    if !inv.memo.is_empty() {
        lines.push(format!("Memo: {}", sanitize_plain_text(&inv.memo)));
    }
    lines.push("Items:".to_string());
    for item in &inv.line_items {
        lines.push(format!(
            "  - {} ({} x {:.2} {}) = {:.2} {}",
            sanitize_plain_text(&item.description),
            format_qty(item.quantity),
            item.unit_price,
            currency,
            item.line_total(),
            currency,
        ));
    }
    lines.push(format!("Subtotal: {:.2} {}", inv.subtotal, currency));
    if inv.tax > 0.0 {
        lines.push(format!("Tax: {:.2} {}", inv.tax, currency));
    }
    lines.push(format!("Total: {:.2} {}", inv.total, currency));
    if let Some(by) = &inv.approved_by {
        lines.push(format!("Approved by: {}", sanitize_plain_text(by)));
    }
    lines.join("\n")
}

/// Escape Markdown special characters and flatten line breaks to prevent Markdown / HTML injection.
pub fn escape_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '#' | '!' | '|' | '<' | '>' | '~' => {
                out.push('\\');
                out.push(ch);
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Render a structured Markdown invoice preview / receipt.
pub fn render_receipt_markdown(inv: &InvoiceRecord) -> String {
    let status_badge = match inv.status {
        InvoiceStatus::Draft => "DRAFT (Awaiting Approval)",
        InvoiceStatus::Sending => "SENDING",
        InvoiceStatus::Sent => "SENT",
    };

    let currency = escape_markdown(&inv.currency);
    let mut out = String::new();
    out.push_str(&format!("# Invoice `{}`\n\n", escape_markdown(&inv.draft_id)));
    out.push_str(&format!("- **Status:** {status_badge}\n"));
    out.push_str(&format!("- **Client:** {}\n", escape_markdown(&inv.client)));
    if !inv.recipient_email.is_empty() {
        out.push_str(&format!(
            "- **Recipient:** {}\n",
            escape_markdown(&inv.recipient_email)
        ));
    }
    if !inv.memo.is_empty() {
        out.push_str(&format!("- **Memo:** {}\n", escape_markdown(&inv.memo)));
    }
    out.push_str(&format!(
        "- **Created:** {}\n",
        inv.created_at.to_rfc3339()
    ));
    if let Some(sent_at) = inv.sent_at {
        out.push_str(&format!("- **Sent:** {}\n", sent_at.to_rfc3339()));
    }
    if let Some(by) = &inv.approved_by {
        out.push_str(&format!("- **Approved By:** {}\n", escape_markdown(by)));
    }

    out.push_str("\n| Description | Qty | Unit Price | Line Total |\n");
    out.push_str("| --- | ---: | ---: | ---: |\n");
    for item in &inv.line_items {
        out.push_str(&format!(
            "| {} | {} | {:.2} {} | {:.2} {} |\n",
            escape_markdown(&item.description),
            format_qty(item.quantity),
            item.unit_price,
            currency,
            item.line_total(),
            currency,
        ));
    }

    out.push_str(&format!(
        "\n- **Subtotal:** {:.2} {}\n",
        inv.subtotal, currency
    ));
    out.push_str(&format!("- **Tax:** {:.2} {}\n", inv.tax, currency));
    out.push_str(&format!(
        "- **Total Due:** **{:.2} {}**\n",
        inv.total, currency
    ));

    out
}

fn format_qty(qty: f64) -> String {
    if (qty.fract()).abs() < 1e-9 {
        format!("{qty:.0}")
    } else {
        format!("{qty:.2}")
    }
}
