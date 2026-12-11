# What the stand-in for Claude Code (`agent-claude.sh` beside this file) fills a `call-last`
# request with: values from the result of the call before it. `Script::write` in `agent.rs`
# leaves this file in `$HOME` as `agent-last.pl` for a script that needs it.
#
# The request, one line of JSON, comes on standard input, and goes to standard output with
# every string value of the form "$last:/json/pointer" replaced by the value at that JSON
# pointer (RFC 6901) in the `data` of the last reply in the file named as the argument
# (`$HOME/agent-results`, a reply a line). A reply holds a tool's result as one line of JSON,
# {"untrusted_content":true,"notice":…,"data":{…}}, in the text of its first content.
#
# A string whose pointer finds nothing is left as it is, and so is every one when there is no
# last reply or it holds no such result. Nothing else of the request is touched: it is not read
# as JSON, only searched for such strings. A string with a `"` or a `\` in its pointer is not
# one of them, and neither is an object's key.

use strict;
use warnings;
use JSON::PP;

my ($results) = @ARGV;
my $request = do { local $/; <STDIN> };
$request = "" unless defined $request;

# The `data` of the last reply's result, in a list of one, or an empty list.
sub last_data {
    return () unless defined $results && open(my $in, "<", $results);
    my $last;
    while (my $line = <$in>) {
        $last = $line;
    }
    close($in);
    return () unless defined $last;
    my $result = eval {
        my $reply = JSON::PP->new->utf8->decode($last);
        JSON::PP->new->decode($reply->{result}{content}[0]{text});
    };
    return () unless ref $result eq "HASH" && exists $result->{data};
    return ($result->{data});
}

# The value at `pointer` in `value`, in a list of one, or an empty list when nothing is there.
sub at {
    my ($value, $pointer) = @_;
    return ($value) if $pointer eq "";
    my @tokens = split m{/}, substr($pointer, 1), -1;
    # `split` makes nothing of an empty string, and "/" names the key that is empty.
    @tokens = ("") unless @tokens;
    for my $token (@tokens) {
        $token =~ s/~1/\//g;
        $token =~ s/~0/~/g;
        if (ref $value eq "HASH") {
            return () unless exists $value->{$token};
            $value = $value->{$token};
        }
        elsif (ref $value eq "ARRAY") {
            return () unless $token =~ /\A(?:0|[1-9][0-9]*)\z/ && $token < @$value;
            $value = $value->[$token];
        }
        else {
            return ();
        }
    }
    return ($value);
}

my @data = last_data();
if (@data) {
    my $json = JSON::PP->new->utf8->allow_nonref->canonical;
    $request =~ s{("\$last:((?:/[^"\\]*)?)")(?!\s*:)}{
        my ($whole, $pointer) = ($1, $2);
        utf8::decode($pointer);
        my @found = at($data[0], $pointer);
        @found ? $json->encode($found[0]) : $whole;
    }ge;
}
print $request;
