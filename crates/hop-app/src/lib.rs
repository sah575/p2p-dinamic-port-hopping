//! Uygulama çekirdeği (Faz 4.1, `docs/FAZ4-PLAN.md` §2.2, §4.1).
//!
//! Arayüzden bağımsız uygulama mantığı: kimlik ve kişi deposu ([`store`]), çevrimdışı
//! kuyruk ve makbuzlar ([`messages`]), sunucu işlemleri ve sunucu üzerinden oturum kurma
//! ([`wan`]), tek bir oturumun yürütülmesi ([`chat`]) ve aynı anda birden çok kişiyle
//! oturum yöneten çevrimiçi düğüm ([`node`]). `hop` CLI'si ve masaüstü uygulaması bunun
//! üzerine ince birer kabuktur.

pub mod account;
pub mod archive;
pub mod chat;
pub mod files;
pub mod messages;
pub mod netwatch;
pub mod node;
pub mod pair;
pub mod store;
pub mod wan;
