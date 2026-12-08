#!/usr/bin/env bash
# ============================================================================
# node_cmd.sh — Node CRUD operations
#
# Provides interactive functions to add, edit, delete, undo-delete, export,
# and import SSH nodes through the TUI form interface.
#
# Key functions:
#   sanitize_yaml_value — escape YAML special chars in scalar value
#   add_node            — fill form -> append to config
#   _edit_node          — fill form -> update node in config
#   perform_delete      — confirm -> remove from config (with undo buffer)
#   _undo_delete        — restore last deleted node
#   export_config       — export as Base64 or file
#   import_config       — import from Base64 or file
# ============================================================================

sanitize_yaml_value() {
    local val="$1"
    val="${val//$'\r'/}"
    val="${val//$'\n'/ }"
    local need_quote=0

    local yaml_lead_re="^[-&*!|>'\`@\[{]"
    if [[ "$val" == *:* || "$val" == *\#* || "$val" == *\"* || "$val" == *\\* ]]; then
        need_quote=1
    elif [[ "$val" =~ ^[[:space:]] || "$val" =~ [[:space:]]$ ]]; then
        need_quote=1
    elif [[ "$val" =~ $yaml_lead_re ]]; then
        need_quote=1
    fi

    if [[ "$need_quote" -eq 1 ]]; then
        val="${val//\\/\\\\}"
        val="${val//\"/\\\"}"
        printf '"%s"\n' "$val"
    else
        printf '%s\n' "$val"
    fi
}

_validate_private_key() {
    local raw_path="$1"
    local expanded_path
    expanded_path=$(_sshm_expand_path "$raw_path")
    if [[ ! -f "$expanded_path" ]]; then
        _echo "${RED}文件不存在: $expanded_path${RESET}"
        return 1
    fi
    if grep -q "PRIVATE KEY" "$expanded_path" 2>/dev/null || ssh-keygen -l -f "$expanded_path" &>/dev/null; then
        return 0
    fi
    _echo "${RED}不是有效的SSH私钥${RESET}"
    return 1
}

# Shared interactive node form for both add and edit flows.
# Populates _FORM_{N,G,H,P,U,T,KP,PS,TAGS}; returns 0 on save, 1 on cancel.
_node_form() {
    local title="$1"
    local n="$2" g="$3" h="$4" p="$5" u="$6" t="$7" kp="$8" ps="$9" tags="${10}"

    while true; do
        local aclabel="密码"
        [[ "$t" == "key" ]] && aclabel="密钥"
        local pass_display="(未设置)"
        [[ -n "$ps" ]] && pass_display="****"
        local tag_max=8
        [[ "$t" == "key" ]] && tag_max=9

        printf '\033[H\033[J'
        echo ""
        _echo "  ${ACCENT:-$BLUE}╭─ ${BOLD}${title}${RESET}${ACCENT:-$BLUE} ───────────────────────────────────────╮${RESET}"
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[1]${RESET} 名称: ${YELLOW}${n:-(未设置)}${RESET}"
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[2]${RESET} 分组: ${CYAN}${g}${RESET}"
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[3]${RESET} 主机: ${YELLOW}${h:-(必填)}${RESET}"
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[4]${RESET} 端口: ${YELLOW}${p}${RESET}"
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[5]${RESET} 用户: ${YELLOW}${u}${RESET}"
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[6]${RESET} 认证: ${YELLOW}${aclabel}${RESET}"
        if [[ "$t" == "key" ]]; then
            _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[7]${RESET} 私钥: ${YELLOW}${kp:-(必填)}${RESET}"
            _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[8]${RESET} 短语: ${YELLOW}${pass_display}${RESET}"
        else
            _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[7]${RESET} 密码: ${YELLOW}${pass_display}${RESET}"
        fi
        _echo "  ${ACCENT:-$BLUE}│${RESET}  ${GREEN}[${tag_max}]${RESET} 标签: ${MAGENTA}${tags:-(无)}${RESET}"
        _echo "  ${ACCENT:-$BLUE}╰──────────────────────────────────────────────────────╯${RESET}"
        echo ""
        if [[ -n "$n" && -n "$h" && ( "$t" != "key" || -n "$kp" ) ]]; then
            _echo "  ${GREEN}Enter${RESET}=保存  ${BLUE}1-${tag_max}${RESET}=编辑  ${RED}q${RESET}=取消"
        else
            _echo "  ${BLUE}1-${tag_max}${RESET}=编辑  ${RED}q${RESET}=取消"
        fi

        local key v
        key=$(_read_key)
        [[ -t 1 ]] && printf '\033[?25h'
        case "$key" in
        EOF)
            return 1
            ;;
        ENTER)
            if [[ -z "$n" || -z "$h" ]]; then
                _echo "\n${RED}名称和主机为必填项${RESET}"; sleep 1; continue
            fi
            if [[ "$t" == "key" && -z "$kp" ]]; then
                _echo "\n${RED}私钥路径不能为空${RESET}"; sleep 1; continue
            fi
            _FORM_N="$n" _FORM_G="$g" _FORM_H="$h" _FORM_P="$p" _FORM_U="$u"
            _FORM_T="$t" _FORM_KP="$kp" _FORM_PS="$ps" _FORM_TAGS="$tags"
            return 0
            ;;
        q|Q)
            return 1
            ;;
        1)
            read -r -p "名称: " v
            v=$(_trim "$v")
            if [[ "$v" == *"|"* ]]; then
                _echo "${RED}名称不能包含 '|' 字符${RESET}"; sleep 1
            elif [[ -n "$v" ]]; then
                n="$v"
            fi
            ;;
        2)
            read -r -p "分组: " v
            v=$(_trim "$v")
            if [[ "$v" == *"|"* ]]; then
                _echo "${RED}分组不能包含 '|' 字符${RESET}"; sleep 1
            elif [[ -n "$v" ]]; then
                g="$v"
            else
                g="Default"
            fi
            ;;
        3)
            while true; do
                read -r -p "主机: " v
                v=$(_trim "$v")
                [[ -z "$v" ]] && { _echo "${RED}主机不能为空${RESET}"; continue; }
                if [[ "$v" =~ [[:space:]\;\|\&\$\`\(\)\{\}\<\>\"\'] ]]; then
                    _echo "${RED}主机包含非法字符${RESET}"; continue
                fi
                h="$v"; break
            done
            ;;
        4)
            while true; do
                read -r -p "端口 (${p}): " v
                v=$(_trim "$v")
                [[ -z "$v" ]] && break
                if [[ "$v" =~ ^[0-9]+$ && "$v" -ge 1 && "$v" -le 65535 ]]; then
                    p="$v"; break
                fi
                _echo "${RED}端口无效 (1-65535)${RESET}"
            done
            ;;
        5)
            while true; do
                read -r -p "用户 (${u}): " v
                v=$(_trim "$v")
                [[ -z "$v" ]] && break
                if [[ "$v" =~ [[:space:]\;\|\&\$\`\(\)\{\}\<\>\"\'] ]]; then
                    _echo "${RED}用户名包含非法字符${RESET}"; continue
                fi
                u="$v"; break
            done
            ;;
        6)
            while true; do
                read -r -p "认证 (1:密码 2:密钥) [${t}]: " v
                v=$(_trim "$v")
                [[ -z "$v" ]] && break
                if [[ "$v" == "1" ]]; then t="pass"; break
                elif [[ "$v" == "2" ]]; then t="key"; break
                fi
                _echo "${RED}请输入 1 或 2${RESET}"
            done
            ;;
        7)
            if [[ "$t" == "key" ]]; then
                while true; do
                    read -r -p "私钥路径: " v
                    v=$(_trim "$v")
                    [[ -z "$v" ]] && break
                    if _validate_private_key "$v"; then
                        kp="$v"; break
                    fi
                done
            else
                read -s -r -p "密码: " v
                echo ""
                [[ -n "$v" ]] && ps="$v"
            fi
            ;;
        8)
            if [[ "$t" == "key" ]]; then
                read -s -r -p "短语: " v
                echo ""
                [[ -n "$v" ]] && ps="$v"
            else
                read -r -p "标签(逗号分隔): " v
                v=$(_trim "$v")
                if [[ "$v" == *"|"* ]]; then
                    _echo "${RED}标签不能包含 '|' 字符${RESET}"; sleep 1
                else
                    tags="$v"
                fi
            fi
            ;;
        9)
            if [[ "$t" == "key" ]]; then
                read -r -p "标签(逗号分隔): " v
                v=$(_trim "$v")
                if [[ "$v" == *"|"* ]]; then
                    _echo "${RED}标签不能包含 '|' 字符${RESET}"; sleep 1
                else
                    tags="$v"
                fi
            fi
            ;;
        esac
        [[ -t 1 ]] && printf '\033[?25l'
    done
}

_edit_node() {
    local target_node="$1"
    local id name group host port type tags
    IFS='|' read -r id name group host port type tags <<<"$target_node"
    read_node_info "$_SSHM_CONF" "$id"

    if ! _node_form "[编辑节点: ${YELLOW}${NODE_NAME:-$name}${BLUE}]" \
        "${NODE_NAME:-$name}" \
        "${NODE_GROUP:-$group}" \
        "${NODE_HOST:-$host}" \
        "${NODE_PORT:-$port}" \
        "${NODE_USER:-root}" \
        "${NODE_TYPE:-$type}" \
        "${NODE_KEYPATH:-}" \
        "${NODE_PASS:-}" \
        "${NODE_TAGS:-${tags:-}}"; then
        _echo "\n${YELLOW}取消编辑${RESET}"; sleep 1; return 0
    fi

    _backup_config
    local tmp_file
    tmp_file=$(_yaml_delete_node "$_SSHM_CONF" "$id") || return 1
    _yaml_append_node "$tmp_file" "$_FORM_N" "$_FORM_G" "$_FORM_H" "$_FORM_P" "$_FORM_U" "$_FORM_T" "$_FORM_PS" "$_FORM_KP" "$_FORM_TAGS"
    if mv "$tmp_file" "$_SSHM_CONF"; then
        chmod 600 "$_SSHM_CONF" 2>/dev/null || true
        _SSHM_CONF_DIRTY=1
        _echo "${GREEN}节点已更新: ${_FORM_N}${RESET}"; sleep 1
    else
        _echo "${RED}保存失败${RESET}"; sleep 1; rm -f "$tmp_file"
    fi
}

_undo_delete() {
    if [[ -z "${_SSHM_DELETED_YAML:-}" ]]; then
        _echo "\n${YELLOW}没有可恢复的节点${RESET}"; sleep 1; return
    fi
    _backup_config
    if [[ ! -s "$_SSHM_CONF" ]]; then
        printf 'nodes:\n' >"$_SSHM_CONF"
    else
        local last_char
        last_char=$(tail -c 1 "$_SSHM_CONF" 2>/dev/null || true)
        [[ -n "$last_char" ]] && printf '\n' >>"$_SSHM_CONF"
    fi
    if printf '%s\n' "${_SSHM_DELETED_YAML}" >>"$_SSHM_CONF"; then
        local name
        name=$(printf '%s\n' "$_SSHM_DELETED_YAML" | head -n1 | sed 's/^[[:space:]]*-[[:space:]]*name:[[:space:]]*//')
        _SSHM_CONF_DIRTY=1
        _echo "${GREEN}已恢复节点: ${name}${RESET}"
        unset _SSHM_DELETED_YAML
    else
        _echo "${RED}恢复失败${RESET}"
    fi
    sleep 1
}

perform_delete() {
    local id="$1"
    [[ "$id" =~ ^[0-9]+$ ]] || { _echo "${RED}无效 ID: $id${RESET}"; sleep 1; return 1; }
    read_node_info "$_SSHM_CONF" "$id"

    if [[ -z "${NODE_HOST:-}" ]]; then
        _echo "${RED}无效 ID: $id (未找到节点)${RESET}"
        sleep 1
        return 1
    fi

    read -r -p "确认永久删除节点 [$NODE_NAME] ? (y/n): " confirm
    if [[ "$confirm" != "y" && "$confirm" != "Y" ]]; then
        _echo "${YELLOW}取消删除操作${RESET}"
        sleep 1
        return 0
    fi

    _SSHM_DELETED_YAML=$(_yaml_node_block "$NODE_NAME" "$NODE_GROUP" "$NODE_HOST" "$NODE_PORT" "$NODE_USER" "$NODE_TYPE" "$NODE_PASS" "$NODE_KEYPATH" "${NODE_TAGS:-}")

    _backup_config
    local tmp_file
    tmp_file=$(_yaml_delete_node "$_SSHM_CONF" "$id") || return 1
    if mv "$tmp_file" "$_SSHM_CONF"; then
        chmod 600 "$_SSHM_CONF" 2>/dev/null || true
        _SSHM_CONF_DIRTY=1
        _echo "${GREEN}节点 [$NODE_NAME] 已成功删除。${RESET}"
    else
        _echo "${RED}错误：写入配置文件失败，备份已保存至 ${_SSHM_CONF}.bak.*${RESET}"
        rm -f "$tmp_file"
        return 1
    fi
    sleep 1
    return 0
}

add_node() {
    if ! _node_form "[添加新节点]" "" "Default" "" "22" "root" "pass" "" "" ""; then
        _echo "\n${YELLOW}取消添加${RESET}"; sleep 1; return 0
    fi

    _backup_config
    _yaml_append_node "$_SSHM_CONF" "$_FORM_N" "$_FORM_G" "$_FORM_H" "$_FORM_P" "$_FORM_U" "$_FORM_T" "$_FORM_PS" "$_FORM_KP" "$_FORM_TAGS"
    chmod 600 "$_SSHM_CONF" 2>/dev/null || true
    _SSHM_CONF_DIRTY=1
    _echo "${GREEN}节点 [${_FORM_N}] 已成功添加。 (${_FORM_H}:${_FORM_P} ${_FORM_U}@${_FORM_T})${RESET}"
    sleep 1
}

export_config() {
    if [[ ! -f "$_SSHM_CONF" ]]; then
        _echo "${RED}配置文件不存在${RESET}"
        sleep 1
        return 1
    fi

    _echo "\n--- ${BLUE}配置导出选项${RESET} ---"
    echo "1) ${YELLOW}屏幕输出 Base64${RESET} (适合复制分享)"
    echo "2) ${YELLOW}保存到文件${RESET} (适合备份)"
    printf "${GREEN}选择导出方式 (1/2): ${RESET}"

    read -r -n 1 export_choice
    echo # 换行

    case $export_choice in
    1)
        _echo "\n--- ${BLUE}BASE64 配置导出${RESET} ---"
        _echo "${YELLOW}注意：此内容包含敏感的密码信息，请妥善保管！${RESET}"
        echo
        if ! base64 < "$_SSHM_CONF" | tr -d '\n'; then
            _echo "${RED}导出失败：无法读取配置文件${RESET}"
            sleep 2
            return 1
        fi
        _echo "\n------------------------"
        read -r -n 1 -p "按任意键返回..."
        echo
        ;;
    2)
        read -r -p "请输入导出文件路径 (默认: ./ssh-manager-config.yaml): " export_file
        export_file=${export_file:-"./ssh-manager-config.yaml"}

        if cp "$_SSHM_CONF" "$export_file"; then
            chmod 600 "$export_file" 2>/dev/null || true
            _echo "${GREEN}配置已导出到: $export_file${RESET}"
        else
            _echo "${RED}导出失败${RESET}"
        fi
        sleep 2
        ;;
    *)
        _echo "${RED}无效选择${RESET}"
        sleep 1
        ;;
    esac
}

import_config() {
    _echo "\n--- ${BLUE}配置导入选项${RESET} ---"
    echo "1) ${YELLOW}从 Base64 字符串导入${RESET} (从剪贴板)"
    echo "2) ${YELLOW}从文件导入${RESET} (从备份文件)"
    printf "${GREEN}选择导入方式 (1/2): ${RESET}"

    read -r -n 1 import_choice
    echo # 换行

    case $import_choice in
    1)
        _echo "${BLUE}从 Base64 字符串导入${RESET}"
        _echo "${YELLOW}警告：此操作将覆盖现有配置！${RESET}"
        read -r -p "是否继续? (y/n): " confirm
        if [[ "$confirm" != "y" && "$confirm" != "Y" ]]; then
            _echo "${YELLOW}取消导入操作${RESET}"
            sleep 1
            return 0
        fi

        read -r -p "粘贴 BASE64 内容: " b64
        if [[ -z "$b64" ]]; then
            _echo "${RED}输入为空，导入失败${RESET}"
            sleep 1
            return 1
        fi

        local b64_clean
        b64_clean=$(echo "$b64" | tr -d '[:space:]')

        if ! echo "$b64_clean" | base64 -d >/dev/null 2>&1; then
            _echo "${RED}无效的 BASE64 格式${RESET}"
            sleep 1
            return 1
        fi

        _backup_config
        if echo "$b64_clean" | base64 -d >"$_SSHM_CONF"; then
            chmod 600 "$_SSHM_CONF" 2>/dev/null || true
            _SSHM_CONF_DIRTY=1
            _echo "${GREEN}配置导入成功${RESET}"
        else
            _echo "${RED}错误：写入配置文件失败，备份已保存${RESET}"
            return 1
        fi
        sleep 1
        return 0
        ;;
    2)
        _echo "${BLUE}从文件导入${RESET}"
        _echo "${YELLOW}警告：此操作将覆盖现有配置！${RESET}"
        read -r -p "是否继续? (y/n): " confirm
        if [[ "$confirm" != "y" && "$confirm" != "Y" ]]; then
            _echo "${YELLOW}取消导入操作${RESET}"
            sleep 1
            return 0
        fi

        read -r -p "请输入配置文件路径: " import_file

        if [[ ! -f "$import_file" ]]; then
            _echo "${RED}文件不存在: $import_file${RESET}"
            sleep 2
            return 1
        fi

        if ! grep -q "^nodes:" "$import_file" 2>/dev/null; then
            _echo "${RED}验证失败：文件可能不是有效的SSH管理器配置文件${RESET}"
            sleep 2
            return 1
        fi

        _backup_config
        if cp "$import_file" "$_SSHM_CONF"; then
            chmod 600 "$_SSHM_CONF" 2>/dev/null || true
            _SSHM_CONF_DIRTY=1
            _echo "${GREEN}配置从文件导入成功: $import_file${RESET}"
        else
            _echo "${RED}导入失败，备份已保存${RESET}"
        fi
        sleep 2
        ;;
    *)
        _echo "${RED}无效选择${RESET}"
        sleep 1
        ;;
    esac
}
