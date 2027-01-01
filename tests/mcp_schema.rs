// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `tools/list` snapshot covers descriptions, input schemas, and annotations.

use crate::mcp_client;
use crate::process_fixture::utf8;

#[test]
fn tool_list_preserves_descriptions_schemas_and_annotations_without_stderr() {
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let listed = client.tools();
    let stderr = client.close();
    assert_eq!(utf8(&stderr), "");
    let tools = &listed["result"]["tools"];
    let mut actual = serde_json::to_string_pretty(tools).unwrap();
    actual.push('\n');
    assert_eq!(actual, include_str!("expected/mcp_tools.json"));

    for tool in tools.as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        let (section, rule) = match name {
            "doc_edit" => (
                &schema["properties"]["edits"]["items"]["properties"]["section"],
                "as in `doc_read`",
            ),
            "doc_find" => (&schema["properties"]["section"], "as in `doc_read`"),
            "doc_read" => {
                let pair = &schema["properties"]["lines"]["items"];
                assert_eq!(pair["type"], "array");
                assert_eq!(pair["items"]["type"], "integer");
                assert_eq!(
                    (&pair["minItems"], &pair["maxItems"]),
                    (&2.into(), &2.into())
                );
                (
                    &schema["properties"]["sections"]["items"],
                    "Leading # marks pick a level",
                )
            }
            _ => panic!("unexpected tool {name}"),
        };
        assert!(section["description"].as_str().unwrap().contains(rule));
    }
}
