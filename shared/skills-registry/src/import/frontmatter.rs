//! Validate SKILL.md YAML metadata as untrusted GitHub content.
//! No aliases, anchors, tags, multi-document YAML or unbounded frontmatter.
use super::*;
use yaml_rust2::{
    YamlLoader,
    scanner::{Scanner, TokenType},
};

const MAX_FRONTMATTER: usize = 16 * 1024;
const MAX_YAML_TOKENS: usize = 1024;
const MAX_DESCRIPTION_CHARS: usize = 1024;

fn frontmatter(bytes: &[u8]) -> Result<String> {
    let source = std::str::from_utf8(bytes).map_err(|_| SkillError::Metadata)?;
    let mut lines = source.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some("---") {
        return Err(SkillError::Metadata);
    }
    let mut yaml = String::new();
    for line in lines {
        if line.trim_end() == "---" {
            return Ok(yaml);
        }
        if yaml.len().saturating_add(line.len()) > MAX_FRONTMATTER {
            return Err(SkillError::Limit);
        }
        yaml.push_str(line);
    }
    Err(SkillError::Metadata)
}

fn reject_yaml_extensions(yaml: &str) -> Result<()> {
    let mut scanner = Scanner::new(yaml.chars());
    for (index, token) in scanner.by_ref().enumerate() {
        if index >= MAX_YAML_TOKENS
            || matches!(
                token.1,
                TokenType::Alias(_) | TokenType::Anchor(_) | TokenType::Tag(_, _)
            )
        {
            return Err(SkillError::Metadata);
        }
    }
    if scanner.get_error().is_some() {
        return Err(SkillError::Metadata);
    }
    Ok(())
}

pub(crate) fn parse_skill(bytes: &[u8], expected_name: &str) -> Result<String> {
    let yaml = frontmatter(bytes)?;
    reject_yaml_extensions(&yaml)?;
    let documents = YamlLoader::load_from_str(&yaml).map_err(|_| SkillError::Metadata)?;
    if documents.len() != 1 || documents[0].as_hash().is_none() {
        return Err(SkillError::Metadata);
    }
    let name = documents[0]["name"].as_str().ok_or(SkillError::Metadata)?;
    let description = documents[0]["description"]
        .as_str()
        .ok_or(SkillError::Metadata)?;
    if name != expected_name
        || !slug(name)
        || description.trim().is_empty()
        || description.chars().count() > MAX_DESCRIPTION_CHARS
    {
        return Err(SkillError::Metadata);
    }
    Ok(description.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_skill_metadata_remains_required() {
        // Indentation of the YAML closing marker is allowed only as trailing whitespace,
        // never as leading whitespace.
        let indented_close = b"---\nname: build-rust\ndescription: Check compile stages.\n ---\n";
        assert_eq!(
            parse_skill(indented_close, "build-rust"),
            Err(SkillError::Metadata)
        );
        let good = b"---\nname: build-rust\ndescription: Check compile stages.\n---\n";
        assert_eq!(
            parse_skill(good, "build-rust").unwrap(),
            "Check compile stages."
        );
        assert_eq!(parse_skill(good, "another"), Err(SkillError::Metadata));
    }

    #[test]
    fn rejects_yaml_aliases_tags_and_multiple_documents() {
        let samples = [
            "---\nname: &item skill\ndescription: safe\n---\n",
            "---\nname: skill\ndescription: *item\n---\n",
            "---\nname: skill\ndescription: !untrusted value\n---\n",
            "---\nname: skill\n---\nname: another\ndescription: safe\n---\n",
        ];
        for sample in samples {
            assert_eq!(
                parse_skill(sample.as_bytes(), "skill"),
                Err(SkillError::Metadata)
            );
        }
    }

    #[test]
    fn rejects_unclosed_or_unbounded_frontmatter() {
        assert_eq!(
            parse_skill(b"---\nname: skill", "skill"),
            Err(SkillError::Metadata)
        );
        let oversized = format!(
            "---\nname: skill\ndescription: {}\n---\n",
            "x".repeat(MAX_FRONTMATTER)
        );
        assert_eq!(
            parse_skill(oversized.as_bytes(), "skill"),
            Err(SkillError::Limit)
        );
    }
}
