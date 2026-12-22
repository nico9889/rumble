//! The rules that say who may do what in a channel, and its groups (`planning/WP-R13-access-rules.md`).
//!
//! The server knows only all of them together: one asks for a channel's rules, and replaces them.

use std::collections::BTreeSet;
use std::fmt;

use mumble_client::mumble_proto::tcp::{acl, Acl};
use mumble_client::permissions::Permissions;
use zeroize::Zeroizing;

/// What the server reads in front of the name of a group, in any number.
const PREFIXES: [char; 4] = ['!', '~', '#', '$'];

/// A word that opens the channels whose rules name it. Whoever may change those rules can read it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(Zeroizing<String>);

impl Token {
    /// `None` for a word that the server would not take as it is written.
    pub fn new(word: &str) -> Option<Self> {
        // `AccessTokens` drops spaces around a token.
        let valid = !word.is_empty() && word.trim() == word && !word.starts_with(PREFIXES) && !word.contains('\n');
        valid.then(|| Self(Zeroizing::new(word.to_string())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Hand-written to redact the word (CLAUDE.md rule).
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Who a rule is for.
#[derive(Clone, PartialEq, Eq)]
pub enum Subject {
    /// A registered user, by number.
    User(u32),
    Everyone,
    Registered,
    /// Who is in the channel that the rule is looked at for: a sub-channel too, where the rule applies there.
    InChannel,
    InSubChannels,
    Group(String),
    Token(Token),
    /// Anything else that the server understands, as it is written there.
    Other(String),
}

impl Subject {
    /// Reads what a rule has in place of a user.
    pub fn parse(text: &str) -> Self {
        match text {
            "all" => Self::Everyone,
            "auth" => Self::Registered,
            "in" => Self::InChannel,
            "sub" => Self::InSubChannels,
            "" | "none" | "out" | "strong" => Self::Other(text.to_string()),
            _ if text.starts_with("sub,") => Self::Other(text.to_string()),
            _ => match text.strip_prefix('#').and_then(Token::new) {
                Some(token) => Self::Token(token),
                None if text.starts_with(PREFIXES) => Self::Other(text.to_string()),
                None => Self::Group(text.to_string()),
            },
        }
    }

    /// `None` for a user, whom the server knows by number.
    fn to_group(&self) -> Option<String> {
        Some(match self {
            Self::User(_) => return None,
            Self::Everyone => "all".into(),
            Self::Registered => "auth".into(),
            Self::InChannel => "in".into(),
            Self::InSubChannels => "sub".into(),
            Self::Group(name) | Self::Other(name) => name.clone(),
            Self::Token(token) => format!("#{}", token.as_str()),
        })
    }
}

/// Hand-written because the text of [`Subject::Other`] can hold a token too, as in `!#word`.
impl fmt::Debug for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User(id) => write!(f, "User({id})"),
            Self::Everyone => f.write_str("Everyone"),
            Self::Registered => f.write_str("Registered"),
            Self::InChannel => f.write_str("InChannel"),
            Self::InSubChannels => f.write_str("InSubChannels"),
            Self::Group(name) => write!(f, "Group({name:?})"),
            Self::Token(token) => write!(f, "Token({token:?})"),
            Self::Other(text) if text.contains('#') => f.write_str("Other(<redacted>)"),
            Self::Other(text) => write!(f, "Other({text:?})"),
        }
    }
}

/// What a rule makes of one permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    NotSet,
    Allow,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub subject: Subject,
    /// Whether it counts in the channel that has it, and in the sub-channels.
    pub applies_here: bool,
    pub applies_below: bool,
    allow: Permissions,
    deny: Permissions,
    /// It is of a channel above, and cannot be changed here.
    pub inherited: bool,
}

impl Rule {
    /// A rule that does nothing yet.
    pub fn new(subject: Subject) -> Self {
        Self { subject, applies_here: true, applies_below: true, allow: Permissions::NONE, deny: Permissions::NONE, inherited: false }
    }

    /// `permission` is a single one.
    pub fn access(&self, permission: Permissions) -> Access {
        // What is allowed and denied at once is denied.
        if self.deny.contains(permission) {
            Access::Deny
        } else if self.allow.contains(permission) {
            Access::Allow
        } else {
            Access::NotSet
        }
    }

    pub fn set_access(&mut self, permission: Permissions, access: Access) {
        let set = |bits: Permissions, on: bool| {
            let others = Permissions::from_bits(bits.bits() & !permission.bits());
            if on { others | permission } else { others }
        };
        self.allow = set(self.allow, access == Access::Allow);
        self.deny = set(self.deny, access == Access::Deny);
    }

    fn is_password(&self) -> bool {
        let granted = self.allow | Permissions::TRAVERSE;
        self.applies_here && !self.inherited && self.deny.is_empty() && granted == password_permissions() && matches!(self.subject, Subject::Token(_))
    }

    /// The rule that comes with a password and keeps out who does not have it.
    fn is_password_barrier(&self) -> bool {
        let denied = self.deny | Permissions::TRAVERSE;
        self.applies_here && !self.inherited && self.allow.is_empty() && denied == password_permissions() && self.subject == Subject::Everyone
    }
}

/// What the official client denies to everyone and allows with the password. Older ones leave out `TRAVERSE`.
fn password_permissions() -> Permissions {
    Permissions::ENTER | Permissions::SPEAK | Permissions::WHISPER | Permissions::TEXT_MESSAGE | Permissions::LINK_CHANNEL | Permissions::TRAVERSE
}

/// A named set of registered users, by number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    /// A channel above has it too, and lets this one use it.
    pub inherited: bool,
    /// Whether the members come from above, and whether the sub-channels get the group.
    pub inherits: bool,
    pub inheritable: bool,
    pub added: BTreeSet<u32>,
    pub excluded: BTreeSet<u32>,
    pub from_above: BTreeSet<u32>,
}

impl Group {
    pub fn new(name: String) -> Self {
        Self {
            name,
            inherited: false,
            inherits: true,
            inheritable: true,
            added: BTreeSet::new(),
            excluded: BTreeSet::new(),
            from_above: BTreeSet::new(),
        }
    }

    /// Whether the channel itself says nothing about it.
    fn only_comes_from_above(&self) -> bool {
        self.inherited && self.inherits && self.inheritable && self.added.is_empty() && self.excluded.is_empty()
    }
}

/// The rules and groups of one channel, with what it gets from the channels above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessRules {
    pub channel_id: u32,
    /// Whether the rules of the channels above count here.
    pub inherits: bool,
    /// In the order in which they count: a later one wins.
    pub rules: Vec<Rule>,
    /// By name.
    pub groups: Vec<Group>,
}

impl From<Acl> for AccessRules {
    fn from(message: Acl) -> Self {
        let inherits = message.inherit_acls();
        let rules = message.acls.into_iter().map(|rule| Rule {
            subject: rule.user_id.map_or_else(|| Subject::parse(rule.group()), Subject::User),
            applies_here: rule.apply_here(),
            applies_below: rule.apply_subs(),
            allow: Permissions::from_bits(rule.grant()),
            deny: Permissions::from_bits(rule.deny()),
            inherited: rule.inherited(),
        });
        let rules = rules.collect();
        let mut groups: Vec<Group> = message
            .groups
            .into_iter()
            .map(|group| Group {
                inherited: group.inherited(),
                inherits: group.inherit(),
                inheritable: group.inheritable(),
                name: group.name,
                added: group.add.into_iter().collect(),
                excluded: group.remove.into_iter().collect(),
                from_above: group.inherited_members.into_iter().collect(),
            })
            .collect();
        // The server sends them in no order.
        groups.sort_by(|one, other| one.name.cmp(&other.name));
        Self { channel_id: message.channel_id, inherits, rules, groups }
    }
}

impl AccessRules {
    /// The channel's own rules and groups, to replace what the server has.
    fn to_message(&self) -> Acl {
        let acls = self.rules.iter().filter(|rule| !rule.inherited).map(|rule| acl::ChanAcl {
            apply_here: Some(rule.applies_here),
            apply_subs: Some(rule.applies_below),
            inherited: Some(false),
            user_id: if let Subject::User(id) = rule.subject { Some(id) } else { None },
            group: rule.subject.to_group(),
            grant: Some(rule.allow.bits()),
            deny: Some(rule.deny.bits()),
        });
        let groups = self.groups.iter().filter(|group| !group.only_comes_from_above()).map(|group| acl::ChanGroup {
            name: group.name.clone(),
            inherited: Some(false),
            inherit: Some(group.inherits),
            inheritable: Some(group.inheritable),
            add: group.added.iter().copied().collect(),
            remove: group.excluded.iter().copied().collect(),
            inherited_members: Vec::new(),
        });
        Acl { channel_id: self.channel_id, inherit_acls: Some(self.inherits), groups: groups.collect(), acls: acls.collect(), query: Some(false) }
    }

    /// Whether the channel itself says the same in both. What comes from above does not count.
    pub fn is_same_change(&self, other: &Self) -> bool {
        self.to_message() == other.to_message()
    }

    /// Whether the server took all of `wanted`. It may have added a rule: whoever changes the rules stays able to.
    pub fn include(&self, wanted: &Self) -> bool {
        let (present, wanted) = (self.to_message(), wanted.to_message());
        // `any` goes on from where the last one was found: the order has to be the same too.
        let mut rules = present.acls.iter();
        let has_rules = wanted.acls.iter().all(|wanted| rules.any(|rule| rule == wanted));
        has_rules && present.inherit_acls == wanted.inherit_acls && present.groups == wanted.groups
    }

    pub fn password(&self) -> Option<&Token> {
        self.rules.iter().rev().find(|rule| rule.is_password()).and_then(|rule| match &rule.subject {
            Subject::Token(token) => Some(token),
            _ => None,
        })
    }

    /// Writes the password as the official client does, and changes or removes the one that is there.
    pub fn set_password(&mut self, password: Option<Token>) {
        let present = self.rules.iter().rposition(Rule::is_password);
        match (present, password) {
            (Some(index), Some(password)) => self.rules[index].subject = Subject::Token(password),
            (None, Some(password)) => {
                let here = |subject| Rule { applies_below: false, ..Rule::new(subject) };
                self.rules.push(Rule { deny: password_permissions(), ..here(Subject::Everyone) });
                self.rules.push(Rule { allow: password_permissions(), ..here(Subject::Token(password)) });
            }
            (Some(index), None) => {
                self.rules.remove(index);
                if let Some(barrier) = self.rules.iter().rposition(Rule::is_password_barrier) {
                    self.rules.remove(barrier);
                }
            }
            (None, None) => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesChange {
    /// Changes or removes only the password.
    Password(Option<Token>),
    /// Replaces all, unless they are no longer as in `known`: then somebody else changed them.
    Replace { known: AccessRules, new: AccessRules },
}

/// What came of a question or a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesAnswer {
    Present(AccessRules),
    /// The server has them so after the change. It drops without a word what it does not accept.
    Changed(AccessRules),
    /// Nothing was changed, because these are not the rules that the change was made from.
    ChangedByOthers(AccessRules),
}

#[derive(Debug)]
enum Step {
    Change(RulesChange),
    /// The change was sent, and the answer will tell what the server made of it.
    Check,
}

/// The change under way, if any: the present rules are asked for before it, and again after it.
#[derive(Debug, Default)]
pub(super) struct RulesQuestions(Option<(u32, Step)>);

impl RulesQuestions {
    /// The question to send. An older change that was not answered is off: nobody waits for it any more.
    pub fn ask(&mut self, channel_id: u32) -> Acl {
        self.0 = None;
        question(channel_id)
    }

    /// The question to send before `change`.
    pub fn change(&mut self, channel_id: u32, change: RulesChange) -> Acl {
        self.0 = Some((channel_id, Step::Change(change)));
        question(channel_id)
    }

    /// The server does not let this user write in `channel_id`: a change there is off. The message can be about anything
    /// done in that channel, but it always names the channel; one that does not counts for all of them.
    pub fn refused(&mut self, channel_id: Option<u32>) {
        self.0.take_if(|(asked, _)| channel_id.is_none_or(|refused| refused == *asked));
    }

    /// What to tell the user, or what to send: the change, and then the question what became of it.
    pub fn answered(&mut self, message: Acl) -> Result<RulesAnswer, [Acl; 2]> {
        let present = AccessRules::from(message);
        let channel_id = present.channel_id;
        let Some((_, step)) = self.0.take_if(|(asked, _)| *asked == channel_id) else { return Ok(RulesAnswer::Present(present)) };
        let new = match step {
            Step::Check => return Ok(RulesAnswer::Changed(present)),
            Step::Change(RulesChange::Password(password)) => {
                let mut new = present;
                new.set_password(password);
                new
            }
            Step::Change(RulesChange::Replace { known, new }) if known.is_same_change(&present) => new,
            Step::Change(RulesChange::Replace { .. }) => return Ok(RulesAnswer::ChangedByOthers(present)),
        };
        self.0 = Some((channel_id, Step::Check));
        Err([new.to_message(), question(channel_id)])
    }
}

fn question(channel_id: u32) -> Acl {
    Acl { channel_id, query: Some(true), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "open-sesame";

    fn rule(group: &str, allow: Permissions, deny: Permissions) -> acl::ChanAcl {
        acl::ChanAcl {
            apply_here: Some(true),
            apply_subs: Some(false),
            inherited: Some(false),
            user_id: None,
            group: Some(group.into()),
            grant: Some(allow.bits()),
            deny: Some(deny.bits()),
        }
    }

    fn message(acls: Vec<acl::ChanAcl>, groups: Vec<acl::ChanGroup>) -> Acl {
        Acl { channel_id: 3, inherit_acls: Some(true), groups, acls, query: Some(false) }
    }

    fn token(word: &str) -> Token {
        Token::new(word).expect("it is a valid token")
    }

    fn password_rules(word: &str, permissions: Permissions) -> [acl::ChanAcl; 2] {
        [rule("all", Permissions::NONE, permissions), rule(&format!("#{word}"), permissions, Permissions::NONE)]
    }

    #[test]
    fn a_password_is_written_as_the_official_client_does() {
        let admins = rule("admin", Permissions::WRITE, Permissions::NONE);
        let mut rules = AccessRules::from(message(vec![admins.clone()], Vec::new()));
        assert_eq!(rules.password(), None);
        rules.set_password(Some(token(SECRET)));
        let [barrier, opening] = password_rules(SECRET, Permissions::from_bits(0x38e));
        assert_eq!(rules.to_message().acls, [admins.clone(), barrier.clone(), opening]);

        rules.set_password(Some(token("other")));
        assert_eq!(rules.password().map(Token::as_str), Some("other"));
        assert_eq!(rules.to_message().acls, [admins.clone(), barrier, password_rules("other", Permissions::from_bits(0x38e))[1].clone()]);

        rules.set_password(None);
        assert_eq!(rules.to_message().acls, [admins]);
        rules.set_password(None);
        assert_eq!(rules.rules.len(), 1);
    }

    #[test]
    fn a_password_of_an_older_client_is_known_and_removed() {
        let mut rules = AccessRules::from(message(password_rules(SECRET, Permissions::from_bits(0x38c)).to_vec(), Vec::new()));
        assert_eq!(rules.password().map(Token::as_str), Some(SECRET));
        rules.set_password(None);
        assert!(rules.rules.is_empty());
    }

    #[test]
    fn a_rule_for_a_token_that_does_something_else_is_no_password() {
        let more = Permissions::from_bits(0x38e) | Permissions::MOVE;
        let inherited = acl::ChanAcl { inherited: Some(true), ..password_rules(SECRET, Permissions::from_bits(0x38e))[1].clone() };
        let rules = AccessRules::from(message(vec![rule("#word", more, Permissions::NONE), inherited], Vec::new()));
        assert_eq!(rules.password(), None);
    }

    #[test]
    fn a_word_that_the_server_would_read_otherwise_is_no_token() {
        for word in ["", " ", " word", "word ", "!word", "#word", "~word", "$word", "a\nb"] {
            assert_eq!(Token::new(word), None, "{word:?}");
        }
        assert_eq!(token("two words!").as_str(), "two words!");
    }

    #[test]
    fn whatever_a_rule_says_goes_back_as_it_came() {
        let unknown = Permissions::from_bits(0x4000_0000);
        for group in ["all", "auth", "in", "sub", "admin", "#word", "", "none", "out", "strong", "~sub,0,1", "sub,1", "!#word", "$ab12", "#!word", "~in"] {
            let sent = message(vec![rule(group, unknown | Permissions::ENTER, Permissions::ENTER)], Vec::new());
            assert_eq!(AccessRules::from(sent.clone()).to_message(), sent, "{group}");
        }
        assert_eq!(Subject::parse("sub"), Subject::InSubChannels);
        assert_eq!(Subject::parse("friends"), Subject::Group("friends".into()));
        let user = message(vec![acl::ChanAcl { user_id: Some(0), group: None, ..rule("", Permissions::WRITE, Permissions::NONE) }], Vec::new());
        assert_eq!(AccessRules::from(user.clone()).to_message(), user);
    }

    #[test]
    fn what_comes_from_above_is_not_sent() {
        let above = acl::ChanGroup { name: "staff".into(), inherited: Some(true), inherited_members: vec![4], ..Default::default() };
        let changed = acl::ChanGroup { name: "admin".into(), add: vec![9, 5], ..above.clone() };
        let inherited = acl::ChanAcl { inherited: Some(true), ..rule("admin", Permissions::WRITE, Permissions::NONE) };
        let rules = AccessRules::from(message(vec![inherited], vec![above, changed]));
        assert_eq!(rules.groups.iter().map(|group| group.name.as_str()).collect::<Vec<_>>(), ["admin", "staff"]);
        let sent = rules.to_message();
        assert!(sent.acls.is_empty());
        let [group] = sent.groups.as_slice() else { panic!("{sent:?}") };
        assert_eq!((group.name.as_str(), group.add.as_slice(), group.inherited_members.len()), ("admin", [5, 9].as_slice(), 0));
    }

    #[test]
    fn rules_that_the_server_dropped_are_noticed() {
        let [one, two] = ["one", "two"].map(|group| rule(group, Permissions::SPEAK, Permissions::NONE));
        let rules = |acls: &[&acl::ChanAcl]| AccessRules::from(message(acls.iter().map(|rule| (*rule).clone()).collect(), Vec::new()));
        let own = rule("$ab12", Permissions::WRITE, Permissions::NONE);
        assert!(rules(&[&one, &two, &own]).include(&rules(&[&one, &two])));
        assert!(!rules(&[&two]).include(&rules(&[&one, &two])));
        assert!(!rules(&[&two, &one]).include(&rules(&[&one, &two])));
        let member = acl::ChanGroup { name: "admin".into(), add: vec![4], ..Default::default() };
        let wanted = AccessRules::from(message(Vec::new(), vec![member]));
        assert!(wanted.include(&wanted) && !rules(&[]).include(&wanted));
    }

    #[test]
    fn a_permission_is_allowed_denied_or_neither() {
        let mut rule = Rule::new(Subject::Everyone);
        assert_eq!(rule.access(Permissions::ENTER), Access::NotSet);
        rule.set_access(Permissions::ENTER, Access::Allow);
        rule.set_access(Permissions::SPEAK, Access::Deny);
        assert_eq!((rule.access(Permissions::ENTER), rule.access(Permissions::SPEAK)), (Access::Allow, Access::Deny));
        rule.allow |= Permissions::SPEAK;
        assert_eq!(rule.access(Permissions::SPEAK), Access::Deny, "both is denied");
        rule.set_access(Permissions::SPEAK, Access::NotSet);
        rule.set_access(Permissions::ENTER, Access::Deny);
        assert_eq!((rule.allow, rule.deny), (Permissions::NONE, Permissions::ENTER));
    }

    #[test]
    fn a_password_changes_the_present_rules() {
        let mut questions = RulesQuestions::default();
        assert!(questions.change(3, RulesChange::Password(Some(token(SECRET)))).query());
        let elsewhere = Acl { channel_id: 8, ..message(Vec::new(), Vec::new()) };
        assert!(matches!(questions.answered(elsewhere), Ok(RulesAnswer::Present(rules)) if rules.channel_id == 8));

        let friends = rule("friends", Permissions::SPEAK, Permissions::NONE);
        let Err([change, again]) = questions.answered(message(vec![friends.clone()], Vec::new())) else { panic!("nothing was sent") };
        assert!(!change.query() && again.query());
        assert_eq!((change.acls.len(), &change.acls[0]), (3, &friends));
        assert!(matches!(questions.answered(change), Ok(RulesAnswer::Changed(rules)) if rules.password() == Some(&token(SECRET))));
        assert!(matches!(questions.answered(message(Vec::new(), Vec::new())), Ok(RulesAnswer::Present(_))));
    }

    #[test]
    fn rules_that_others_changed_are_not_replaced() {
        let known = AccessRules::from(message(vec![rule("friends", Permissions::SPEAK, Permissions::NONE)], Vec::new()));
        let new = AccessRules { rules: Vec::new(), ..known.clone() };
        let replace = || RulesChange::Replace { known: known.clone(), new: new.clone() };
        let mut questions = RulesQuestions::default();
        questions.change(3, replace());
        let changed = message(vec![rule("friends", Permissions::NONE, Permissions::SPEAK)], Vec::new());
        assert_eq!(questions.answered(changed.clone()), Ok(RulesAnswer::ChangedByOthers(changed.into())));

        questions.change(3, replace());
        assert_eq!(questions.answered(known.to_message()), Err([new.to_message(), question(3)]));

        // Something else was refused, in another channel.
        questions.change(3, replace());
        questions.refused(Some(4));
        assert_eq!(questions.answered(known.to_message()), Err([new.to_message(), question(3)]));

        // Neither a refused change nor one that nobody waits for any more is made later.
        questions.change(3, replace());
        questions.refused(Some(3));
        assert_eq!(questions.answered(known.to_message()), Ok(RulesAnswer::Present(known.clone())));
        questions.change(3, replace());
        questions.refused(None);
        assert_eq!(questions.answered(known.to_message()), Ok(RulesAnswer::Present(known.clone())));
        questions.change(3, replace());
        questions.ask(3);
        assert_eq!(questions.answered(known.to_message()), Ok(RulesAnswer::Present(known.clone())));
    }

    #[test]
    fn no_token_is_shown_in_debug_text() {
        let rules = ["#open-sesame", "!#open-sesame", "~!#open-sesame"].map(|group| rule(group, Permissions::ENTER, Permissions::NONE));
        let rules = AccessRules::from(message(rules.to_vec(), Vec::new()));
        let shown = format!("{rules:?} {:?}", RulesChange::Password(Some(token(SECRET))));
        assert!(!shown.contains(SECRET), "{shown}");
    }
}
