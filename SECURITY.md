# Güvenlik politikası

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
