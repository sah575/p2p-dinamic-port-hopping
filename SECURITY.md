# Security policy

**English** · Türkçe below

hop4z is a research prototype; vulnerability reports are welcome.

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's private reporting:
**Security → Report a vulnerability** on the repository page. Include the affected component
(core, server, desktop, Android), steps to reproduce and the possible impact. We will respond
within a reasonable time; please keep details private until a fix is released.

Out of scope: denial-of-service, brute-force and social-engineering attempts against the
example server (`188.132.198.43`) — please don't.

Design notes: the server never sees or stores message content (end-to-end encryption between
the two devices); clients pin the server certificate by fingerprint; port hopping does not
provide anonymity against a global passive observer — it raises the cost of targeted attacks
on a fixed port and of casual monitoring.

---

# Güvenlik politikası (Türkçe)

hop4z bir araştırma prototipidir; güvenlik açığı bildirimlerini memnuniyetle karşılarız.

## Açık bildirme

Lütfen güvenlik açıklarını **herkese açık issue olarak açmayın**. GitHub'ın özel bildirim
özelliğini kullanın: depo sayfasında **Security → Report a vulnerability**.

Bildirimde olabildiğince şunları yazın: etkilenen bileşen (çekirdek, sunucu, masaüstü,
Android), yeniden üretme adımları, olası etki. Makul bir süre içinde dönüş yapılır; düzeltme
yayınlanana kadar ayrıntıların gizli tutulmasını rica ederiz.

## Kapsam

- Protokol ve şifreleme (`crates/hop-core`, `docs/protocol-v2.md`)
- İstemciler (CLI, masaüstü, Android) ve sunucu (`crates/hop-server`)
- Örnek sunucunun yapılandırması (`deploy/`)

Örnek sunucuya (`188.132.198.43`) yönelik hizmet engelleme (DoS) denemeleri, kaba kuvvet ve
sosyal mühendislik kapsam dışıdır; lütfen yapmayın.

## Tasarım notları

- Sunucu mesaj içeriği görmez ve saklamaz; içerik iki cihaz arasında uçtan uca şifrelidir.
- İstemciler sunucu sertifikasını gömülü parmak iziyle doğrular (pinning).
- Port hopping, tüm trafiği gören küresel bir gözlemciye karşı gizlilik sağlamaz; amaç sabit
  porta yönelik hedefli saldırıları ve kolay izlemeyi zorlaştırmaktır.
