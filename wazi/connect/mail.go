package main

import (
	"encoding/base64"
	"encoding/json"
	"strings"
)

type part struct {
	MimeType string
	Headers  []struct{ Name, Value string }
	Body     struct{ Data string }
	Parts    []part
}

func mailText(b []byte) string {
	var m struct {
		Id, Snippet string
		Payload     part
	}
	if json.Unmarshal(b, &m) != nil {
		return "Message could not be decoded."
	}
	out := []string{"ID " + m.Id}
	for _, h := range m.Payload.Headers {
		switch strings.ToLower(h.Name) {
		case "from", "date", "subject":
			out = append(out, h.Name+" "+h.Value)
		}
	}
	var plain, html []string
	var visit func(part)
	visit = func(p part) {
		if d, e := base64.RawURLEncoding.DecodeString(strings.TrimRight(p.Body.Data, "=")); e == nil && len(d) > 0 {
			if p.MimeType == "text/plain" {
				plain = append(plain, string(d))
			} else if p.MimeType == "text/html" {
				html = append(html, string(d))
			}
		}
		for _, child := range p.Parts {
			visit(child)
		}
	}
	visit(m.Payload)
	if len(plain) == 0 {
		plain = html
	}
	if len(plain) == 0 {
		plain = []string{m.Snippet}
	}
	return strings.Join(append(out, plain...), "\n")
}
